//! Checksums of text and files, computed by the Windows crypto library.

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use windows::Win32::Security::Cryptography::{
    BCRYPT_ALG_HANDLE, BCRYPT_HASH_HANDLE, BCRYPT_MD5_ALG_HANDLE, BCRYPT_SHA1_ALG_HANDLE,
    BCRYPT_SHA256_ALG_HANDLE, BCRYPT_SHA512_ALG_HANDLE, BCryptCreateHash, BCryptDestroyHash,
    BCryptFinishHash, BCryptHashData,
};

use super::{Ask, Row, Run};
use crate::core::types::ExecOutcome;

const FILE_CHUNK: usize = 1 << 20;

const ALGORITHMS: [(&str, &str, BCRYPT_ALG_HANDLE, usize); 4] = [
    ("sha256", "SHA-256", BCRYPT_SHA256_ALG_HANDLE, 32),
    ("md5", "MD5", BCRYPT_MD5_ALG_HANDLE, 16),
    ("sha1", "SHA-1", BCRYPT_SHA1_ALG_HANDLE, 20),
    ("sha512", "SHA-512", BCRYPT_SHA512_ALG_HANDLE, 64),
];

pub(super) const FILE_ACTIONS: &[&str] = &["sha256", "md5", "sha1", "sha512"];

pub(super) fn rows(ask: &Ask, out: &mut Vec<Row>) {
    let Some(text) = ask.text_or_clipboard() else {
        return;
    };
    if let Some(path) = existing_file(&text) {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        for (id, label, ..) in ALGORITHMS {
            out.push(Row::call(
                format!("{label} of {name}"),
                "Reads the file, then copies its checksum",
                id,
                "Compute and Copy",
                path.to_string_lossy(),
            ));
        }
        return;
    }
    for (_, label, algorithm, size) in ALGORITHMS {
        if let Ok(digest) = digest(algorithm, size, &mut text.as_bytes()) {
            out.push(Row::value(digest, label));
        }
    }
    out.push(Row::value(
        blake3::hash(text.as_bytes()).to_hex().as_str(),
        "BLAKE3",
    ));
    out.push(Row::value(
        format!("{:08x}", crc32(text.as_bytes())),
        "CRC-32",
    ));
}

pub(super) fn run(run: &Run) -> Result<ExecOutcome> {
    let (_, label, algorithm, size) = ALGORITHMS
        .into_iter()
        .find(|(id, ..)| *id == run.action)
        .ok_or_else(|| anyhow!("Unknown checksum {}", run.action))?;
    let mut file = File::open(run.payload).with_context(|| format!("open {}", run.payload))?;
    let text = digest(algorithm, size, &mut file)?;
    Ok(ExecOutcome::CopyAndToast {
        toast: format!("Copied {label} {text}"),
        text,
    })
}

/// A path from typed text or from Explorer's "Copy as path", which adds quotes.
fn existing_file(text: &str) -> Option<PathBuf> {
    let path = Path::new(text.trim().trim_matches('"'));
    // Network paths can block for seconds, so only drive paths are probed.
    let drive_path = text.trim().trim_start_matches('"').get(1..3) == Some(":\\");
    (drive_path && path.is_file()).then(|| path.to_owned())
}

struct Hasher(BCRYPT_HASH_HANDLE);

impl Drop for Hasher {
    fn drop(&mut self) {
        // SAFETY: The handle came from BCryptCreateHash and is destroyed once.
        let _ = unsafe { BCryptDestroyHash(self.0) };
    }
}

fn digest(algorithm: BCRYPT_ALG_HANDLE, size: usize, input: &mut dyn Read) -> Result<String> {
    let mut handle = BCRYPT_HASH_HANDLE::default();
    // SAFETY: The algorithm is a built-in pseudo handle and `handle` is a valid out pointer.
    // Windows allocates the hash object itself because no buffer is given.
    unsafe { BCryptCreateHash(algorithm, &mut handle, None, None, 0) }.ok()?;
    let hasher = Hasher(handle);
    let mut buffer = vec![0u8; FILE_CHUNK.min(64 * 1024)];
    loop {
        let read = input.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        // SAFETY: The handle is live and the slice covers exactly the bytes just read.
        unsafe { BCryptHashData(hasher.0, &buffer[..read], 0) }.ok()?;
    }
    let mut output = vec![0u8; size];
    // SAFETY: `output` has the digest length this algorithm requires.
    unsafe { BCryptFinishHash(hasher.0, &mut output, 0) }.ok()?;
    if output.iter().all(|byte| *byte == 0) {
        bail!("Windows returned an empty checksum");
    }
    Ok(output.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn crc32(bytes: &[u8]) -> u32 {
    !bytes.iter().fold(!0u32, |crc, byte| {
        (0..8).fold(crc ^ u32::from(*byte), |crc, _| {
            (crc >> 1) ^ (0xedb8_8320 & (crc & 1).wrapping_neg())
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hash(id: &str, text: &str) -> String {
        let (.., algorithm, size) = ALGORITHMS.into_iter().find(|a| a.0 == id).unwrap();
        digest(algorithm, size, &mut text.as_bytes()).unwrap()
    }

    #[test]
    fn digests_match_published_vectors() {
        assert_eq!(hash("md5", "abc"), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(hash("md5", ""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(
            hash("sha1", "abc"),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
        assert_eq!(
            hash("sha256", "abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert!(hash("sha512", "abc").starts_with("ddaf35a193617abacc417349ae204131"));
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
    }

    #[test]
    fn long_input_is_hashed_in_chunks() {
        let text = "a".repeat(1_000_000);
        assert_eq!(
            hash("sha256", &text),
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
        );
    }

    #[test]
    fn only_drive_paths_are_treated_as_files() {
        let exe = std::env::current_exe().unwrap();
        let quoted = format!("\"{}\"", exe.display());
        assert_eq!(existing_file(&quoted).as_deref(), Some(exe.as_path()));
        assert_eq!(existing_file(r"\\server\share\file"), None);
        assert_eq!(existing_file("Cargo.toml"), None);
    }
}
