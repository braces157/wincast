//! Asks Windows for icons in a process of its own.
//!
//! The shell keeps every icon it hands out, and the extensions it loads to make them, for as long
//! as the process lives. After a day of searching that is about 60 MB, several times what the rest
//! of Wincast needs. A helper that ends when no icon was needed for a while gives all of it back,
//! and a broken shell extension takes down the helper instead of the launcher.

use std::io::{self, Read, Write};
use std::os::windows::process::CommandExt;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use super::RgbaIcon;
use super::shell::small_shell_icon;
use crate::platform::launch::ComApartmentGuard;

pub const HELPER_FLAG: &str = "--icon-helper";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// Generous, for a disk that has to spin up. An extension that takes longer counts as stuck.
const REPLY_LIMIT: Duration = Duration::from_secs(8);
const MAX_PATH_BYTES: usize = 128 * 1024;
const MAX_SIDE_PX: u32 = 256;

/// The helper: answers one request after the other until the launcher closes the pipe.
pub fn run_icon_helper() -> anyhow::Result<()> {
    let _apartment = ComApartmentGuard::init_sta()?;
    let (mut requests, mut replies) = (io::stdin().lock(), io::stdout().lock());
    // The first reply only says that the helper works.
    write_reply(&mut replies, None)?;
    while let Ok(path) = read_request(&mut requests) {
        write_reply(&mut replies, small_shell_icon(&path).as_ref())?;
    }
    Ok(())
}

fn write_request(to: &mut impl Write, path: &str) -> io::Result<()> {
    to.write_all(&(path.len() as u32).to_le_bytes())?;
    to.write_all(path.as_bytes())?;
    to.flush()
}

fn read_request(from: &mut impl Read) -> io::Result<String> {
    let len = read_u32(from)? as usize;
    if len > MAX_PATH_BYTES {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut path = vec![0; len];
    from.read_exact(&mut path)?;
    String::from_utf8(path).map_err(|_| io::ErrorKind::InvalidData.into())
}

/// No icon is one without pixels.
fn write_reply(to: &mut impl Write, icon: Option<&RgbaIcon>) -> io::Result<()> {
    let (width, height) = icon.map_or((0, 0), |icon| (icon.width, icon.height));
    to.write_all(&width.to_le_bytes())?;
    to.write_all(&height.to_le_bytes())?;
    if let Some(icon) = icon {
        to.write_all(&icon.rgba)?;
    }
    to.flush()
}

fn read_reply(from: &mut impl Read) -> io::Result<Option<RgbaIcon>> {
    let (width, height) = (read_u32(from)?, read_u32(from)?);
    if width == 0 || height == 0 {
        return Ok(None);
    }
    if width > MAX_SIDE_PX || height > MAX_SIDE_PX {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut rgba = vec![0; width as usize * height as usize * 4];
    from.read_exact(&mut rgba)?;
    Ok(Some(RgbaIcon {
        width,
        height,
        rgba,
    }))
}

fn read_u32(from: &mut impl Read) -> io::Result<u32> {
    let mut bytes = [0; 4];
    from.read_exact(&mut bytes)?;
    Ok(u32::from_le_bytes(bytes))
}

pub(super) struct IconHelper {
    process: Child,
    requests: ChildStdin,
    replies: Receiver<Option<RgbaIcon>>,
}

impl IconHelper {
    fn start() -> io::Result<Self> {
        let mut process = Command::new(std::env::current_exe()?)
            .arg(HELPER_FLAG)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()?;
        let (Some(requests), Some(mut output)) = (process.stdin.take(), process.stdout.take())
        else {
            return Err(io::ErrorKind::BrokenPipe.into());
        };
        // Pipes have no time limit of their own.
        let (tx, replies) = mpsc::channel();
        let reader = std::thread::Builder::new().name("wincast-icon-pipe".into());
        reader.spawn(move || {
            while let Ok(icon) = read_reply(&mut output) {
                if tx.send(icon).is_err() {
                    break;
                }
            }
        })?;
        let helper = Self {
            process,
            requests,
            replies,
        };
        helper.next_reply()?;
        Ok(helper)
    }

    fn fetch(&mut self, path: &str) -> io::Result<Option<RgbaIcon>> {
        write_request(&mut self.requests, path)?;
        self.next_reply()
    }

    fn next_reply(&self) -> io::Result<Option<RgbaIcon>> {
        self.replies
            .recv_timeout(REPLY_LIMIT)
            .map_err(io::Error::other)
    }
}

impl Drop for IconHelper {
    fn drop(&mut self) {
        // It has nothing to save, and one that is stuck would never see its input close.
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

/// Icons from Windows for the icon worker.
pub(super) enum ShellIcons {
    Resting,
    Helper(IconHelper),
    /// No helper could be started, for example because the program file was moved meanwhile.
    InProcess(Option<ComApartmentGuard>),
}

impl ShellIcons {
    pub(super) fn new() -> Self {
        if cfg!(test) {
            // The program that runs is the test runner, which is no helper.
            Self::in_process()
        } else {
            Self::Resting
        }
    }

    fn in_process() -> Self {
        Self::InProcess(
            ComApartmentGuard::init_sta()
                .inspect_err(|err| eprintln!("Shell icon extraction unavailable: {err}"))
                .ok(),
        )
    }

    pub(super) fn fetch(&mut self, path: &str) -> Option<RgbaIcon> {
        if matches!(self, Self::Resting) {
            *self = IconHelper::start().map_or_else(
                |err| {
                    eprintln!("Icon helper unavailable: {err}");
                    Self::in_process()
                },
                Self::Helper,
            );
        }
        match self {
            Self::Resting => None,
            Self::Helper(helper) => helper.fetch(path).unwrap_or_else(|err| {
                eprintln!("Icon helper stopped at {path}: {err}");
                *self = Self::Resting;
                None
            }),
            Self::InProcess(apartment) => {
                apartment.as_ref()?;
                small_shell_icon(path)
            }
        }
    }

    pub(super) fn has_helper(&self) -> bool {
        matches!(self, Self::Helper(_))
    }

    pub(super) fn rest(&mut self) {
        if self.has_helper() {
            *self = Self::Resting;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_and_replies_survive_the_pipe() {
        let mut pipe = Vec::new();
        write_request(&mut pipe, r"C:\Büro\日本.exe").unwrap();
        write_request(&mut pipe, "").unwrap();
        let mut from = pipe.as_slice();
        assert_eq!(read_request(&mut from).unwrap(), r"C:\Büro\日本.exe");
        assert_eq!(read_request(&mut from).unwrap(), "");
        assert!(read_request(&mut from).is_err());

        let icon = RgbaIcon {
            width: 2,
            height: 1,
            rgba: vec![10, 13, 0, 255, 1, 2, 3, 4],
        };
        let mut pipe = Vec::new();
        write_reply(&mut pipe, None).unwrap();
        write_reply(&mut pipe, Some(&icon)).unwrap();
        let mut from = pipe.as_slice();
        assert!(read_reply(&mut from).unwrap().is_none());
        assert_eq!(read_reply(&mut from).unwrap().unwrap(), icon);
        assert!(read_reply(&mut from).is_err());
    }

    #[test]
    fn impossible_sizes_are_refused_before_any_memory_is_taken() {
        assert!(read_request(&mut [0xff; 8].as_slice()).is_err());
        assert!(read_reply(&mut [0xff; 8].as_slice()).is_err());
    }
}
