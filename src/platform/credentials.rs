use anyhow::{Context, Result, anyhow};
use windows::Win32::Foundation::ERROR_NOT_FOUND;
use windows::Win32::Security::Credentials::{
    CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredFree, CredReadW,
    CredWriteW,
};
use windows::core::{HRESULT, PCWSTR, PWSTR};

struct CredentialGuard(*mut CREDENTIALW);

impl Drop for CredentialGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CredFree(self.0.cast()) };
        }
    }
}

pub fn store_secret(target_name: &str, secret: &str) -> Result<()> {
    let mut target_wide = encode_wide(target_name);
    let mut blob = secret.as_bytes().to_vec();
    let blob_size = u32::try_from(blob.len()).context("secret exceeds Win32 credential size")?;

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
        .map_err(|e| anyhow!("CredWriteW failed for '{target_name}': {e}"))?;
    Ok(())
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

    let _guard = CredentialGuard(raw_cred);
    if raw_cred.is_null() {
        return Ok(None);
    }

    let slice = unsafe {
        let cred = &*raw_cred;
        if cred.CredentialBlob.is_null() || cred.CredentialBlobSize == 0 {
            &[]
        } else {
            std::slice::from_raw_parts(cred.CredentialBlob, cred.CredentialBlobSize as usize)
        }
    };

    let text = String::from_utf8(slice.to_vec())
        .with_context(|| format!("credential '{target_name}' is not valid UTF-8"))?;
    Ok(Some(text))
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
