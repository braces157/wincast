//! The icon helper is this program started a second time, so only the real binary can show that it
//! answers and that it ends with the launcher.

use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[test]
fn icon_helper_answers_until_its_input_closes() {
    let mut helper = Command::new(env!("CARGO_BIN_EXE_wincast"))
        .arg("--icon-helper")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut requests = helper.stdin.take().unwrap();
    let mut replies = helper.stdout.take().unwrap();
    let mut reply = || {
        let mut size = [0; 8];
        replies.read_exact(&mut size).unwrap();
        let [width, height] = [&size[..4], &size[4..]]
            .map(|bytes| u32::from_le_bytes(bytes.try_into().unwrap()) as usize);
        let mut rgba = vec![0; width * height * 4];
        replies.read_exact(&mut rgba).unwrap();
        (width, height, rgba)
    };
    assert_eq!(reply().0, 0, "the greeting");

    let windows = std::env::var("SystemRoot").unwrap();
    for (path, exists) in [
        (format!(r"{windows}\explorer.exe"), true),
        (format!(r"{windows}\no such program.exe"), false),
        (format!(r"{windows}\win.ini"), true),
    ] {
        requests
            .write_all(&(path.len() as u32).to_le_bytes())
            .unwrap();
        requests.write_all(path.as_bytes()).unwrap();
        let (width, height, rgba) = reply();
        assert_eq!(width > 0, exists, "{path}");
        assert!(width <= 96 && height <= 96, "{path}: {width} x {height}");
        assert_eq!(rgba.iter().any(|&byte| byte != 0), exists, "{path}");
    }

    drop(requests);
    let limit = Instant::now() + Duration::from_secs(10);
    while helper.try_wait().unwrap().is_none() {
        assert!(Instant::now() < limit, "the helper outlived its launcher");
        std::thread::sleep(Duration::from_millis(20));
    }
}
