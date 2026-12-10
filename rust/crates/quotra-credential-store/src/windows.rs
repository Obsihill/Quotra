//! Fixed-target Win32 Credential Manager operations; never called by tests.
use crate::{Error, Indeterminate, Provider, RawReader, RawStore, MAX_BLOB_BYTES};
use std::ptr;
use windows_sys::Win32::{
    Foundation::ERROR_NOT_FOUND,
    Security::Credentials::{
        CredDeleteW, CredFree, CredReadW, CredWriteW, CREDENTIALW, CRED_PERSIST_LOCAL_MACHINE,
        CRED_TYPE_GENERIC,
    },
};
use zeroize::{Zeroize, Zeroizing};

/// Construction is inert; this type only reads fixed QuotraRust generic targets.
#[derive(Default)]
pub struct WindowsRawReader;

/// No IO on construction. Calls use only the fixed QuotraRust targets.
#[derive(Default)]
pub struct WindowsCredentialStore;

impl RawReader for WindowsCredentialStore {
    fn read(&self, provider: Provider) -> Result<Option<Zeroizing<Vec<u8>>>, Error> {
        WindowsRawReader.read(provider)
    }
}

impl RawStore for WindowsCredentialStore {
    fn write(&self, provider: Provider, blob: &[u8]) -> Result<(), Indeterminate> {
        write_with(provider, blob, |c, flags| {
            // SAFETY: write_with maintains all input buffers throughout this call.
            unsafe { CredWriteW(c, flags) }
        })
    }

    fn delete(&self, provider: Provider) -> Result<(), Indeterminate> {
        delete_with(provider, |target, kind, flags| {
            // SAFETY: fixed NUL-terminated target lives throughout this call.
            unsafe { CredDeleteW(target, kind, flags) }
        })
    }
}

// Synchronous, injectable boundary: tests use only fake functions, never Win32 IO.
fn write_with(
    provider: Provider,
    blob: &[u8],
    ffi: impl FnOnce(*const CREDENTIALW, u32) -> i32,
) -> Result<(), Indeterminate> {
    if blob.is_empty() || blob.len() > MAX_BLOB_BYTES {
        return Err(Indeterminate);
    }
    let mut target: Vec<u16> = provider.target().encode_utf16().chain(Some(0)).collect();
    let mut username: Vec<u16> = "api-key".encode_utf16().chain(Some(0)).collect();
    let credential = CREDENTIALW {
        Type: CRED_TYPE_GENERIC,
        TargetName: target.as_mut_ptr(),
        CredentialBlobSize: blob.len() as u32,
        CredentialBlob: blob.as_ptr() as *mut u8,
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        UserName: username.as_mut_ptr(),
        ..Default::default()
    };
    if ffi(&credential, 0) == 0 {
        Err(Indeterminate)
    } else {
        Ok(())
    }
}
fn delete_with(
    provider: Provider,
    ffi: impl FnOnce(*const u16, u32, u32) -> i32,
) -> Result<(), Indeterminate> {
    let target: Vec<u16> = provider.target().encode_utf16().chain(Some(0)).collect();
    if ffi(target.as_ptr(), CRED_TYPE_GENERIC, 0) == 0 {
        Err(Indeterminate)
    } else {
        Ok(())
    }
}

// CredReadW gives ownership of one allocated block; never expose pointers to callers.
struct Credential(*mut CREDENTIALW);
impl Drop for Credential {
    fn drop(&mut self) {
        unsafe {
            let c = &mut *self.0;
            // Best effort: erase the documented blob before freeing the OS buffer.
            // Do not trust a malformed size enough to form an oversized slice.
            if !c.CredentialBlob.is_null() && (c.CredentialBlobSize as usize) <= MAX_BLOB_BYTES {
                std::slice::from_raw_parts_mut(c.CredentialBlob, c.CredentialBlobSize as usize)
                    .zeroize();
            }
            CredFree(self.0.cast());
        }
    }
}
impl RawReader for WindowsRawReader {
    fn read(&self, provider: Provider) -> Result<Option<Zeroizing<Vec<u8>>>, Error> {
        let target: Vec<u16> = provider.target().encode_utf16().chain(Some(0)).collect();
        let mut out = ptr::null_mut();
        // SAFETY: fixed NUL-terminated target, valid output pointer, documented flags/type.
        let ok = unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut out) };
        if ok == 0 {
            // Capture before any other OS call. Only ERROR_NOT_FOUND means absence.
            return if std::io::Error::last_os_error().raw_os_error() == Some(ERROR_NOT_FOUND as i32)
            {
                Ok(None)
            } else {
                Err(Error::Unavailable)
            };
        }
        if out.is_null() {
            return Err(Error::Corrupt);
        }
        let credential = Credential(out);
        // SAFETY: success returns an allocated CREDENTIALW valid until CredFree.
        let c = unsafe { &*credential.0 };
        let len = c.CredentialBlobSize as usize;
        if c.Type != CRED_TYPE_GENERIC
            || len > MAX_BLOB_BYTES
            || (len != 0 && c.CredentialBlob.is_null())
        {
            return Err(Error::Corrupt);
        }
        let bytes = if len == 0 {
            &[][..]
        } else {
            // SAFETY: CredReadW returns the complete blob in its allocated block.
            unsafe { std::slice::from_raw_parts(c.CredentialBlob, len) }
        };
        Ok(Some(Zeroizing::new(bytes.to_vec())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn check_wide(ptr: *const u16, expected: &str) {
        let expected: Vec<u16> = expected.encode_utf16().chain(Some(0)).collect();
        // SAFETY: the injected calls receive our live, NUL-terminated test buffers.
        let actual = unsafe { std::slice::from_raw_parts(ptr, expected.len()) };
        assert_eq!(actual, expected);
    }

    #[test]
    fn injected_win32_mutations_use_fixed_fields_and_report_unknown_on_error() {
        let state = RefCell::new(Some(b"synthetic-old".to_vec()));
        let p = Provider::OpenCodeGo;
        for after in [false, true] {
            *state.borrow_mut() = Some(b"synthetic-old".to_vec());
            let result = write_with(p, b"synthetic-new", |ptr, flags| {
                // SAFETY: write_with supplies a valid credential for this call only.
                let c = unsafe { &*ptr };
                assert_eq!(flags, 0);
                assert_eq!(c.Type, CRED_TYPE_GENERIC);
                assert_eq!(c.Persist, CRED_PERSIST_LOCAL_MACHINE);
                assert_eq!(c.AttributeCount, 0);
                check_wide(c.TargetName, p.target());
                check_wide(c.UserName, "api-key");
                let blob = unsafe {
                    std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize)
                };
                if after {
                    *state.borrow_mut() = Some(blob.to_vec());
                }
                0
            });
            assert_eq!(result, Err(Indeterminate));
            assert_eq!(
                state.borrow().as_deref(),
                Some(if after {
                    &b"synthetic-new"[..]
                } else {
                    &b"synthetic-old"[..]
                })
            );
            let result = delete_with(p, |ptr, kind, flags| {
                check_wide(ptr, p.target());
                assert_eq!(kind, CRED_TYPE_GENERIC);
                assert_eq!(flags, 0);
                if after {
                    *state.borrow_mut() = None;
                }
                0
            });
            assert_eq!(result, Err(Indeterminate));
            assert_eq!(state.borrow().is_none(), after);
        }
        assert_eq!(write_with(p, b"synthetic", |_, _| 1), Ok(()));
        assert_eq!(delete_with(p, |_, _, _| 1), Ok(()));
        assert_eq!(
            write_with(p, &[], |_, _| panic!("must reject before FFI")),
            Err(Indeterminate)
        );
        assert_eq!(
            write_with(p, &vec![0; MAX_BLOB_BYTES + 1], |_, _| panic!(
                "must reject before FFI"
            )),
            Err(Indeterminate)
        );
    }
}
