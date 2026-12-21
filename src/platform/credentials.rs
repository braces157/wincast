use anyhow::{Result, anyhow};
use windows::Win32::Foundation::ERROR_NOT_FOUND;
use windows::Win32::Security::Credentials::{
    CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredFree, CredReadW,
    CredWriteW,
};
use windows::core::{HRESULT, PCWSTR, PWSTR};

struct CredentialGuard(std::ptr::NonNull<CREDENTIALW>);

impl CredentialGuard {
    fn blob(&mut self) -> &mut [u8] {
        // SAFETY: CredReadW owns the allocation until this guard calls CredFree.
        // The slice cannot outlive the guard's exclusive borrow.
        let cred = unsafe { self.0.as_mut() };
        if cred.CredentialBlob.is_null() || cred.CredentialBlobSize == 0 {
            return &mut [];
        }
        unsafe {
            std::slice::from_raw_parts_mut(cred.CredentialBlob, cred.CredentialBlobSize as usize)
        }
    }
}

impl Drop for CredentialGuard {
    fn drop(&mut self) {
        zeroize_bytes(self.blob());
        unsafe { CredFree(self.0.as_ptr().cast()) };
    }
}

fn zeroize_bytes(buf: &mut [u8]) {
    for byte in buf.iter_mut() {
        // SAFETY: `byte` is a valid, exclusively borrowed u8.
        unsafe { std::ptr::write_volatile(byte, 0) };
    }
    std::hint::black_box(&*buf);
}

pub fn store_secret(target_name: &str, secret: &str) -> Result<()> {
    let mut target_wide = encode_wide(target_name);
    let mut blob = secret.as_bytes().to_vec();
    let result = match u32::try_from(blob.len()) {
        Ok(blob_size) => {
            let cred = CREDENTIALW {
                Type: CRED_TYPE_GENERIC,
                TargetName: PWSTR(target_wide.as_mut_ptr()),
                CredentialBlobSize: blob_size,
                CredentialBlob: if blob.is_empty() {
                    std::ptr::null_mut()
                } else {
                    blob.as_mut_ptr()
                },
                Persist: CRED_PERSIST_LOCAL_MACHINE,
                ..Default::default()
            };
            unsafe { CredWriteW(&cred, 0) }
                .map_err(|e| anyhow!("CredWriteW failed for '{target_name}': {e}"))
        }
        Err(_) => Err(anyhow!("secret exceeds Win32 credential size")),
    };
    zeroize_bytes(&mut blob);
    result
}

pub fn read_secret(target_name: &str) -> Result<Option<String>> {
    let target_wide = encode_wide(target_name);
    let mut raw_cred: *mut CREDENTIALW = std::ptr::null_mut();

    let res = unsafe {
        CredReadW(
            PCWSTR(target_wide.as_ptr()),
            CRED_TYPE_GENERIC,
            None,
            &mut raw_cred,
        )
    };

    if let Err(err) = res {
        if err.code() == HRESULT::from_win32(ERROR_NOT_FOUND.0) {
            return Ok(None);
        }
        return Err(anyhow!("CredReadW failed for '{target_name}': {err}"));
    }

    let Some(raw_cred) = std::ptr::NonNull::new(raw_cred) else {
        return Ok(None);
    };
    let mut credential = CredentialGuard(raw_cred);
    let text = std::str::from_utf8(credential.blob())
        .map_err(|_| anyhow!("credential '{target_name}' is not valid UTF-8"))?;
    Ok(Some(text.to_owned()))
}

pub fn delete_secret(target_name: &str) -> Result<()> {
    let target_wide = encode_wide(target_name);
    let res = unsafe { CredDeleteW(PCWSTR(target_wide.as_ptr()), CRED_TYPE_GENERIC, None) };
    if let Err(err) = res {
        if err.code() == HRESULT::from_win32(ERROR_NOT_FOUND.0) {
            return Ok(());
        }
        return Err(anyhow!("CredDeleteW failed for '{target_name}': {err}"));
    }
    Ok(())
}

fn encode_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_utf16_with_null_terminator() {
        let wide = encode_wide("Wincast/ai/openai");
        assert_eq!(wide.last().copied(), Some(0));
        let decoded = String::from_utf16(&wide[..wide.len() - 1]).unwrap();
        assert_eq!(decoded, "Wincast/ai/openai");
    }

    #[test]
    fn read_missing_secret_returns_none() {
        let res = read_secret("Wincast/nonexistent_test_key_9f8e7d6c").unwrap();
        assert_eq!(res, None);
    }
}
