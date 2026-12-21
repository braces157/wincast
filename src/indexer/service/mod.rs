use crate::indexer::arena::FileHit;

mod codec;
mod dispatcher;
mod install;
mod lifecycle;
mod server;
#[cfg(test)]
mod tests;
mod transport;

use codec::{CMD_REBUILD, CMD_STATUS, MAX_RESULTS};
pub use codec::{
    ServiceStatusInfo, decode_search_request, decode_search_response, decode_status_response,
    encode_search_request, encode_search_response, encode_status_response,
};
pub use dispatcher::{run_foreground_ntfs_server, run_windows_service_dispatcher};
pub use install::{
    install_and_start_service, installed_service_exe_path, launch_elevated_service_action,
    uninstall_service,
};
use transport::send_pipe_request;

pub const NTFS_SERVICE_NAME: &str = "WincastNtfsIndex";

pub const NTFS_SERVICE_DISPLAY: &str = "Wincast Instant NTFS File Indexer";

pub const NTFS_PIPE_NAME: &str = r"\\.\pipe\WincastNtfsIndex";

pub fn query_service_status() -> Option<ServiceStatusInfo> {
    let resp = send_pipe_request(&[CMD_STATUS]).ok()?;
    decode_status_response(&resp)
}

pub fn query_service_search(query: &str, limit: usize) -> Option<Vec<FileHit>> {
    let req = encode_search_request(query, limit.min(MAX_RESULTS as usize) as u32);
    let resp = send_pipe_request(&req).ok()?;
    decode_search_response(&resp)
}

pub fn trigger_service_rebuild() -> bool {
    send_pipe_request(&[CMD_REBUILD])
        .ok()
        .is_some_and(|r| r.first().copied() == Some(1))
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}
