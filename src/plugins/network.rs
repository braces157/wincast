//! Addresses, listening ports, DNS, ping and saved Wi-Fi networks.
//!
//! Listing rows only reads local tables. Anything that sends a packet waits for Enter.

use std::collections::HashMap;
use std::ffi::c_void;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, ToSocketAddrs};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use windows::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, HANDLE};
use windows::Win32::NetworkManagement::Dns::{
    DNS_QUERY_STANDARD, DNS_RECORDW, DNS_TYPE, DNS_TYPE_A, DNS_TYPE_AAAA, DNS_TYPE_CNAME,
    DNS_TYPE_MX, DNS_TYPE_NS, DNS_TYPE_TEXT, DnsFree, DnsFreeRecordList, DnsQuery_W,
};
use windows::Win32::NetworkManagement::IpHelper::{
    GAA_FLAG_INCLUDE_GATEWAYS, GAA_FLAG_SKIP_ANYCAST, GAA_FLAG_SKIP_MULTICAST,
    GetAdaptersAddresses, GetExtendedTcpTable, ICMP_ECHO_REPLY, IP_ADAPTER_ADDRESSES_LH,
    IcmpCloseHandle, IcmpCreateFile, IcmpSendEcho, MIB_TCP6ROW_OWNER_PID, MIB_TCPROW_OWNER_PID,
    TCP_TABLE_OWNER_PID_LISTENER,
};
use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows::Win32::NetworkManagement::WiFi::{
    WLAN_INTERFACE_INFO_LIST, WLAN_PROFILE_GET_PLAINTEXT_KEY, WLAN_PROFILE_INFO_LIST,
    WlanCloseHandle, WlanEnumInterfaces, WlanFreeMemory, WlanGetProfile, WlanGetProfileList,
    WlanOpenHandle,
};
use windows::Win32::Networking::WinSock::{
    AF_INET, AF_INET6, AF_UNSPEC, SOCKADDR, SOCKADDR_IN, SOCKADDR_IN6, SOCKET_ADDRESS,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::core::{GUID, HSTRING, PWSTR};

use super::provider::words_match;
use super::{Ask, Row, Run};
use crate::core::types::{ExecOutcome, PreviewContent, PreviewMetaRow, ViewMode};

const PUBLIC_IP_URL: &str = "https://api.ipify.org";
const MAX_RESPONSE_BYTES: u64 = 1024 * 1024;

/// Fetches a small text document. Only called from slow actions, off the UI thread.
pub(super) fn fetch(url: &str) -> Result<String> {
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(8)))
        .user_agent("Wincast")
        .build();
    let agent: ureq::Agent = config.into();
    let mut response = agent
        .get(url)
        .call()
        .map_err(|err| anyhow!("Request failed: {err}"))?;
    Ok(response
        .body_mut()
        .with_config()
        .limit(MAX_RESPONSE_BYTES)
        .read_to_string()?)
}

/// Shows a text answer in the details pane.
pub(super) fn show_text(title: &str, text: String, meta: Vec<PreviewMetaRow>) -> ExecOutcome {
    ExecOutcome::ShowPreview(PreviewContent::Rich {
        title: title.to_owned(),
        is_code: text.contains('\n'),
        text,
        image_path: None,
        meta,
    })
}

// ---- Addresses ----

struct Adapter {
    name: String,
    addresses: Vec<IpAddr>,
    gateways: Vec<IpAddr>,
    dns: Vec<IpAddr>,
    mac: String,
}

/// # Safety
/// `address` must describe a live socket address of the length it states.
unsafe fn read_address(address: &SOCKET_ADDRESS) -> Option<IpAddr> {
    let raw: *const SOCKADDR = address.lpSockaddr;
    if raw.is_null() {
        return None;
    }
    // SAFETY: The family field selects the structure, as WinSock defines it.
    unsafe {
        match (*raw).sa_family {
            AF_INET => {
                let bytes = (*raw.cast::<SOCKADDR_IN>())
                    .sin_addr
                    .S_un
                    .S_addr
                    .to_ne_bytes();
                Some(Ipv4Addr::from(bytes).into())
            }
            AF_INET6 => {
                let bytes = (*raw.cast::<SOCKADDR_IN6>()).sin6_addr.u.Byte;
                Some(Ipv6Addr::from(bytes).into())
            }
            _ => None,
        }
    }
}

fn adapters() -> Vec<Adapter> {
    let flags = GAA_FLAG_INCLUDE_GATEWAYS | GAA_FLAG_SKIP_ANYCAST | GAA_FLAG_SKIP_MULTICAST;
    let mut bytes = 16 * 1024u32;
    // The structures need 8-byte alignment, so the buffer is made of u64 values.
    let mut buffer: Vec<u64>;
    loop {
        buffer = vec![0; bytes as usize / 8 + 1];
        let first = buffer.as_mut_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
        // SAFETY: `buffer` holds at least `bytes` bytes and outlives every read below.
        let status = unsafe {
            GetAdaptersAddresses(AF_UNSPEC.0.into(), flags, None, Some(first), &mut bytes)
        };
        const BUFFER_OVERFLOW: u32 = 111;
        match status {
            0 => break,
            BUFFER_OVERFLOW if bytes < 1 << 20 => {}
            _ => return Vec::new(),
        }
    }
    let mut found = Vec::new();
    let mut next = buffer.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
    // SAFETY: Windows links the list through pointers into `buffer` and ends it with null.
    unsafe {
        while let Some(adapter) = next.as_ref() {
            next = adapter.Next;
            const LOOPBACK: u32 = 24;
            if adapter.OperStatus != IfOperStatusUp || adapter.IfType == LOOPBACK {
                continue;
            }
            let mut addresses = Vec::new();
            let mut unicast = adapter.FirstUnicastAddress;
            while let Some(entry) = unicast.as_ref() {
                addresses.extend(read_address(&entry.Address));
                unicast = entry.Next;
            }
            let mut gateways = Vec::new();
            let mut gateway = adapter.FirstGatewayAddress;
            while let Some(entry) = gateway.as_ref() {
                gateways.extend(read_address(&entry.Address));
                gateway = entry.Next;
            }
            let mut dns = Vec::new();
            let mut server = adapter.FirstDnsServerAddress;
            while let Some(entry) = server.as_ref() {
                dns.extend(read_address(&entry.Address));
                server = entry.Next;
            }
            let length = (adapter.PhysicalAddressLength as usize).min(8);
            let mac: Vec<String> = adapter.PhysicalAddress[..length]
                .iter()
                .map(|byte| format!("{byte:02X}"))
                .collect();
            // IPv4 first: it is the one people ask for.
            addresses.sort_by_key(|address| !address.is_ipv4());
            found.push(Adapter {
                name: adapter.FriendlyName.to_string().unwrap_or_default(),
                addresses,
                gateways,
                dns,
                mac: mac.join(":"),
            });
        }
    }
    // The adapter with a gateway is the one that reaches the internet.
    found.sort_by_key(|adapter| adapter.gateways.is_empty());
    found
}

fn join(addresses: &[IpAddr]) -> String {
    let text: Vec<String> = addresses.iter().map(IpAddr::to_string).collect();
    text.join(", ")
}

pub(super) fn ip_rows(ask: &Ask, out: &mut Vec<Row>) {
    for adapter in adapters() {
        if !words_match(ask.text, &adapter.name, "") {
            continue;
        }
        let Some(first) = adapter.addresses.first() else {
            continue;
        };
        out.push(
            Row::value(first.to_string(), &adapter.name)
                .meta("Addresses", join(&adapter.addresses))
                .meta("Gateway", join(&adapter.gateways))
                .meta("DNS", join(&adapter.dns))
                .meta("MAC", &adapter.mac),
        );
    }
    if ask.text.is_empty() {
        out.push(Row::call(
            "Look Up Public IP Address",
            "Asks api.ipify.org",
            "public_ip",
            "Look Up and Copy",
            "",
        ));
        out.push(Row::call(
            "Flush DNS Cache",
            "Forget cached names, for example after moving a site",
            "flush_dns",
            "Flush",
            "",
        ));
    }
}

// ---- Ports ----

struct Listener {
    port: u16,
    address: IpAddr,
    pid: u32,
}

fn listeners() -> Vec<Listener> {
    let mut found = Vec::new();
    for family in [AF_INET, AF_INET6] {
        let mut bytes = 0u32;
        let mut buffer: Vec<u32> = Vec::new();
        // The table can grow between the two calls, so the size is asked again a few times.
        let filled = (0..4).any(|_| {
            buffer.resize(bytes as usize / 4 + 1, 0);
            // SAFETY: `buffer` holds at least `bytes` bytes.
            let status = unsafe {
                GetExtendedTcpTable(
                    Some(buffer.as_mut_ptr().cast()),
                    &mut bytes,
                    false,
                    family.0.into(),
                    TCP_TABLE_OWNER_PID_LISTENER,
                    0,
                )
            };
            status == ERROR_SUCCESS.0
        });
        if !filled {
            continue;
        }
        let count = buffer[0] as usize;
        let rows = &buffer[1..];
        // Ports arrive in network byte order in the low half of a 32-bit field.
        let port = |raw: u32| u16::from_be(raw as u16);
        if family == AF_INET {
            const WORDS: usize = size_of::<MIB_TCPROW_OWNER_PID>() / 4;
            let (records, _) = rows.as_chunks::<WORDS>();
            found.extend(records.iter().take(count).map(|row| Listener {
                address: Ipv4Addr::from(row[1].to_ne_bytes()).into(),
                port: port(row[2]),
                pid: row[5],
            }));
        } else {
            const WORDS: usize = size_of::<MIB_TCP6ROW_OWNER_PID>() / 4;
            let (records, _) = rows.as_chunks::<WORDS>();
            found.extend(records.iter().take(count).map(|row| {
                let mut address = [0u8; 16];
                for (bytes, word) in address.as_chunks_mut::<4>().0.iter_mut().zip(row) {
                    bytes.copy_from_slice(&word.to_ne_bytes());
                }
                Listener {
                    address: Ipv6Addr::from(address).into(),
                    port: port(row[5]),
                    pid: row[13],
                }
            }));
        }
    }
    found
}

fn process_names() -> HashMap<u32, String> {
    let mut names = HashMap::new();
    // SAFETY: The snapshot handle is closed below, and the entry carries its own size.
    unsafe {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return names;
        };
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut more = Process32FirstW(snapshot, &mut entry).is_ok();
        while more {
            let name = &entry.szExeFile;
            let end = name
                .iter()
                .position(|unit| *unit == 0)
                .unwrap_or(name.len());
            names.insert(entry.th32ProcessID, String::from_utf16_lossy(&name[..end]));
            more = Process32NextW(snapshot, &mut entry).is_ok();
        }
        let _ = CloseHandle(snapshot);
    }
    names
}

pub(super) fn port_rows(ask: &Ask, out: &mut Vec<Row>) {
    let names = process_names();
    // One program often listens on IPv4 and IPv6; those become a single row.
    let mut rows: HashMap<(u16, u32), Vec<IpAddr>> = HashMap::new();
    for listener in listeners() {
        rows.entry((listener.port, listener.pid))
            .or_default()
            .push(listener.address);
    }
    let mut rows: Vec<_> = rows.into_iter().collect();
    rows.sort_by_key(|((port, pid), _)| (*port, *pid));
    for ((port, pid), addresses) in rows {
        let name = names.get(&pid).map_or("System", String::as_str);
        let shown = port.to_string();
        let found = shown == ask.text
            || (ask.text.parse::<u16>().is_err() && words_match(ask.text, name, ""));
        if !found {
            continue;
        }
        let binds = join(&addresses);
        let mut row = Row::call(
            format!("{port}  {name}"),
            format!("Process {pid} · listening on {binds}"),
            "show_process",
            "Show Process to End It",
            format!("{pid}:{port}"),
        )
        .meta("Port", &shown)
        .meta("Process", name)
        .meta("PID", pid.to_string())
        .meta("Listens on", binds);
        if addresses.iter().any(accepts_localhost) {
            row = row.action(
                "open_local",
                format!("Open localhost:{port}"),
                "Ctrl+Shift+O",
            );
        }
        out.push(row.action("copy_pid", "Copy PID", "Ctrl+Shift+C"));
    }
    if out.is_empty() && !ask.text.is_empty() {
        out.push(Row::hint(
            format!("Nothing listens on “{}”", ask.text),
            "Type a port number or a program name",
            "port ",
        ));
    }
}

fn accepts_localhost(address: &IpAddr) -> bool {
    address.is_unspecified() || *address == Ipv4Addr::LOCALHOST || *address == Ipv6Addr::LOCALHOST
}

fn port_target(payload: &str) -> Result<(u32, u16)> {
    let (pid, port) = payload.split_once(':').context("Missing port")?;
    Ok((pid.parse()?, port.parse()?))
}

fn local_url(pid: u32, port: u16) -> Option<String> {
    listeners()
        .into_iter()
        .any(|listener| {
            listener.pid == pid && listener.port == port && accepts_localhost(&listener.address)
        })
        .then(|| format!("http://localhost:{port}"))
}

// ---- DNS and ping ----

/// Host name of a typed address or link. Rejects anything that is not a plain name.
fn host_of(text: &str) -> Option<&str> {
    let text = text.trim();
    let text = text.split_once("://").map_or(text, |(_, rest)| rest);
    let host = text.split(['/', '?', '#']).next()?;
    let host = if host.parse::<Ipv6Addr>().is_ok() {
        host
    } else {
        host.split(':').next()?
    };
    let plain = |c: char| c.is_alphanumeric() || matches!(c, '-' | '.' | '_' | ':');
    (!host.is_empty() && host.len() <= 253 && host.chars().all(plain)).then_some(host)
}

pub(super) fn dns_rows(ask: &Ask, out: &mut Vec<Row>) {
    if let Some(host) = host_of(ask.text) {
        out.push(Row::call(
            format!("Look Up {host}"),
            "A, AAAA, CNAME, MX, NS and TXT records",
            "dns",
            "Look Up",
            host,
        ));
    }
}

pub(super) fn ping_rows(ask: &Ask, out: &mut Vec<Row>) {
    let typed = host_of(ask.text);
    for host in typed.into_iter().chain(
        ["1.1.1.1", "8.8.8.8"]
            .into_iter()
            .filter(|_| ask.text.is_empty()),
    ) {
        out.push(Row::call(
            format!("Ping {host}"),
            "Four packets",
            "ping",
            "Ping",
            host,
        ));
    }
}

fn query_dns(host: &str, kind: DNS_TYPE) -> Vec<String> {
    let mut list = std::ptr::null_mut();
    let mut found = Vec::new();
    // SAFETY: The wide query function returns DNS_RECORDW values. The list is freed once, after
    // the last read, and each union field is chosen by the record's own type.
    unsafe {
        let status = DnsQuery_W(
            &HSTRING::from(host),
            kind,
            DNS_QUERY_STANDARD,
            None,
            &mut list,
            None,
        );
        if status != ERROR_SUCCESS {
            return found;
        }
        let mut next = list.cast::<DNS_RECORDW>().cast_const();
        while let Some(record) = next.as_ref() {
            next = record.pNext;
            let text = |value: PWSTR| value.to_string().unwrap_or_default();
            if record.wType != kind.0 {
                continue;
            }
            found.push(match kind {
                DNS_TYPE_A => Ipv4Addr::from(record.Data.A.IpAddress.to_ne_bytes()).to_string(),
                DNS_TYPE_AAAA => Ipv6Addr::from(record.Data.AAAA.Ip6Address.IP6Byte).to_string(),
                DNS_TYPE_MX => {
                    let mail = record.Data.MX;
                    format!("{} {}", mail.wPreference, text(mail.pNameExchange))
                }
                DNS_TYPE_TEXT => {
                    let strings = &record.Data.TXT;
                    std::slice::from_raw_parts(
                        strings.pStringArray.as_ptr(),
                        strings.dwStringCount as usize,
                    )
                    .iter()
                    .map(|part| text(*part))
                    .collect()
                }
                _ => text(record.Data.PTR.pNameHost),
            });
        }
        DnsFree(Some(list.cast_const().cast()), DnsFreeRecordList);
    }
    found
}

fn look_up(host: &str) -> Result<ExecOutcome> {
    let kinds = [
        ("A", DNS_TYPE_A),
        ("AAAA", DNS_TYPE_AAAA),
        ("CNAME", DNS_TYPE_CNAME),
        ("MX", DNS_TYPE_MX),
        ("NS", DNS_TYPE_NS),
        ("TXT", DNS_TYPE_TEXT),
    ];
    let lines: Vec<String> = kinds
        .into_iter()
        .flat_map(|(label, kind)| {
            query_dns(host, kind)
                .into_iter()
                .map(move |value| format!("{label:<6}{value}"))
        })
        .collect();
    if lines.is_empty() {
        return Err(anyhow!("No DNS records for {host}"));
    }
    let count = lines.len().to_string();
    Ok(show_text(
        host,
        lines.join("\n"),
        vec![PreviewMetaRow::new("Records", count)],
    ))
}

fn ping(host: &str) -> Result<ExecOutcome> {
    const PACKETS: usize = 4;
    const TIMEOUT_MS: u32 = 1_000;
    let address = (host, 0)
        .to_socket_addrs()
        .map_err(|_| anyhow!("Unknown host {host}"))?
        .find_map(|address| match address.ip() {
            IpAddr::V4(address) => Some(address),
            IpAddr::V6(_) => None,
        })
        .ok_or_else(|| anyhow!("{host} has no IPv4 address to ping"))?;
    // SAFETY: The call has no parameters, and the handle is closed below.
    let handle = unsafe { IcmpCreateFile() }.context("open ICMP")?;
    let payload = [0x57u8; 32];
    let mut times = Vec::new();
    let mut lines = Vec::new();
    for number in 1..=PACKETS {
        // Room for one reply, its echoed payload and the 8 bytes Windows asks for.
        let mut reply = [0u64; (size_of::<ICMP_ECHO_REPLY>() + 32 + 16).div_ceil(8)];
        // SAFETY: Both buffers live through the call and their exact sizes are given.
        let count = unsafe {
            IcmpSendEcho(
                handle,
                u32::from_ne_bytes(address.octets()),
                payload.as_ptr().cast(),
                payload.len() as u16,
                None,
                reply.as_mut_ptr().cast(),
                size_of_val(&reply) as u32,
                TIMEOUT_MS,
            )
        };
        // SAFETY: `reply` is aligned for the structure, which Windows filled when count > 0.
        let answer = (count > 0).then(|| unsafe { &*reply.as_ptr().cast::<ICMP_ECHO_REPLY>() });
        match answer.filter(|answer| answer.Status == 0) {
            Some(answer) => {
                times.push(answer.RoundTripTime);
                lines.push(format!("{number}  {} ms", answer.RoundTripTime));
            }
            None => lines.push(format!("{number}  no reply")),
        }
    }
    // SAFETY: The handle came from IcmpCreateFile and is closed once.
    let _ = unsafe { IcmpCloseHandle(handle) };
    if times.is_empty() {
        return Err(anyhow!("{host} did not reply"));
    }
    let average = times.iter().sum::<u32>() / times.len() as u32;
    Ok(show_text(
        &format!("Ping {host}"),
        lines.join("\n"),
        vec![
            PreviewMetaRow::new("Address", address.to_string()),
            PreviewMetaRow::new("Average", format!("{average} ms")),
            PreviewMetaRow::new("Replies", format!("{} of {PACKETS}", times.len())),
        ],
    ))
}

// ---- Wi-Fi ----

struct Wlan(HANDLE);

impl Wlan {
    fn open() -> Option<Self> {
        const CLIENT_VERSION: u32 = 2;
        let (mut version, mut handle) = (0, HANDLE::default());
        // SAFETY: Both out pointers are valid. The handle is closed by `drop`.
        let status = unsafe { WlanOpenHandle(CLIENT_VERSION, None, &mut version, &mut handle) };
        (status == 0).then_some(Self(handle))
    }

    /// Every saved network with the adapter that stores it.
    fn networks(&self) -> Vec<(GUID, String)> {
        let mut found: Vec<(GUID, String)> = Vec::new();
        let mut adapters: *mut WLAN_INTERFACE_INFO_LIST = std::ptr::null_mut();
        // SAFETY: Windows allocates each list with the count it states in its header. Both are
        // read before they are freed.
        unsafe {
            if WlanEnumInterfaces(self.0, None, &mut adapters) != 0 {
                return found;
            }
            let list = std::slice::from_raw_parts(
                (&raw const (*adapters).InterfaceInfo)
                    .cast::<windows::Win32::NetworkManagement::WiFi::WLAN_INTERFACE_INFO>(),
                (*adapters).dwNumberOfItems as usize,
            );
            for adapter in list {
                let mut profiles: *mut WLAN_PROFILE_INFO_LIST = std::ptr::null_mut();
                if WlanGetProfileList(self.0, &adapter.InterfaceGuid, None, &mut profiles) != 0 {
                    continue;
                }
                let names = std::slice::from_raw_parts(
                    (&raw const (*profiles).ProfileInfo)
                        .cast::<windows::Win32::NetworkManagement::WiFi::WLAN_PROFILE_INFO>(),
                    (*profiles).dwNumberOfItems as usize,
                );
                for profile in names {
                    let name = &profile.strProfileName;
                    let end = name
                        .iter()
                        .position(|unit| *unit == 0)
                        .unwrap_or(name.len());
                    let name = String::from_utf16_lossy(&name[..end]);
                    if found.iter().all(|(_, known)| *known != name) {
                        found.push((adapter.InterfaceGuid, name));
                    }
                }
                WlanFreeMemory(profiles.cast::<c_void>());
            }
            WlanFreeMemory(adapters.cast::<c_void>());
        }
        found
    }

    fn profile_xml(&self, adapter: &GUID, name: &str) -> Option<String> {
        let mut xml = PWSTR::null();
        let mut flags = WLAN_PROFILE_GET_PLAINTEXT_KEY;
        // SAFETY: Windows allocates a terminated string, which is copied and then freed.
        unsafe {
            let status = WlanGetProfile(
                self.0,
                adapter,
                &HSTRING::from(name),
                None,
                &mut xml,
                Some(&mut flags),
                None,
            );
            if status != 0 {
                return None;
            }
            let text = xml.to_string().ok();
            WlanFreeMemory(xml.0.cast::<c_void>());
            text
        }
    }
}

impl Drop for Wlan {
    fn drop(&mut self) {
        // SAFETY: The handle came from WlanOpenHandle and is closed once.
        unsafe { WlanCloseHandle(self.0, None) };
    }
}

pub(super) fn wifi_rows(ask: &Ask, out: &mut Vec<Row>) {
    let networks = Wlan::open().map(|wlan| wlan.networks()).unwrap_or_default();
    for (_, name) in networks {
        if words_match(ask.text, &name, "") {
            out.push(
                Row::call(
                    &name,
                    "Saved Wi-Fi network",
                    "wifi_password",
                    "Copy Password",
                    &name,
                )
                .action("wifi_qr", "Show QR Code to Join", "Ctrl+Enter")
                .action("copy", "Copy Name", "Ctrl+Shift+C"),
            );
        }
    }
    if out.is_empty() && ask.text.is_empty() {
        out.push(Row::hint(
            "No saved Wi-Fi networks",
            "This PC has not joined any",
            "wifi",
        ));
    }
}

fn xml_value(xml: &str, tag: &str) -> Option<String> {
    let (_, rest) = xml.split_once(&format!("<{tag}>"))?;
    let (value, _) = rest.split_once(&format!("</{tag}>"))?;
    Some(
        value
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&apos;", "'")
            .replace("&amp;", "&"),
    )
}

/// The saved password, or "" for an open network.
fn wifi_password(name: &str) -> Result<String> {
    let wlan = Wlan::open().ok_or_else(|| anyhow!("Wi-Fi is not available"))?;
    let (adapter, _) = wlan
        .networks()
        .into_iter()
        .find(|(_, known)| known == name)
        .ok_or_else(|| anyhow!("{name} is no longer saved"))?;
    let xml = wlan
        .profile_xml(&adapter, name)
        .ok_or_else(|| anyhow!("Windows did not return {name}"))?;
    if xml_value(&xml, "protected").as_deref() == Some("true") {
        return Err(anyhow!(
            "Windows shows this password to administrators only"
        ));
    }
    Ok(xml_value(&xml, "keyMaterial").unwrap_or_default())
}

// ---- Actions ----

pub(super) fn run(run: &Run) -> Result<ExecOutcome> {
    match run.action {
        "public_ip" => {
            let text = fetch(PUBLIC_IP_URL)?.trim().to_owned();
            let address: IpAddr = text.parse().map_err(|_| anyhow!("Unexpected reply"))?;
            Ok(ExecOutcome::CopyAndToast {
                toast: format!("Copied {address}"),
                text: address.to_string(),
            })
        }
        "flush_dns" => {
            let done = super::power::hidden_command("ipconfig.exe")
                .arg("/flushdns")
                .status()?;
            if !done.success() {
                return Err(anyhow!("Windows did not flush the DNS cache"));
            }
            Ok(ExecOutcome::Toast("DNS cache flushed".into()))
        }
        // Ending a process goes through the guarded Kill Process view.
        "show_process" => Ok(ExecOutcome::SwitchModeWithQuery(
            ViewMode::KillProcess,
            port_target(run.payload)?.0.to_string(),
        )),
        "copy_pid" => Ok(ExecOutcome::CopyAndToast {
            toast: "Copied PID".into(),
            text: port_target(run.payload)?.0.to_string(),
        }),
        "open_local" => {
            let (pid, port) = port_target(run.payload)?;
            let url = local_url(pid, port)
                .ok_or_else(|| anyhow!("That process stopped listening on localhost:{port}"))?;
            crate::platform::launch::open_on_monitor(&url, run.env.target_monitor)?;
            Ok(ExecOutcome::Hide)
        }
        "dns" => look_up(run.payload),
        "ping" => ping(run.payload),
        "wifi_password" => {
            let password = wifi_password(run.payload)?;
            if password.is_empty() {
                return Ok(ExecOutcome::Toast("This network has no password".into()));
            }
            Ok(ExecOutcome::CopyAndToast {
                toast: format!("Copied the password of {}", run.payload),
                text: password,
            })
        }
        "wifi_qr" => {
            let password = wifi_password(run.payload)?;
            let code = super::qr::wifi_code(run.payload, &password);
            let image =
                super::qr::draw_preview(&code).ok_or_else(|| anyhow!("Too long for a QR code"))?;
            Ok(ExecOutcome::ShowPreview(PreviewContent::Pixels {
                image: std::sync::Arc::new(image),
                text: format!("Scan to join {}", run.payload),
                meta: Vec::new(),
            }))
        }
        other => Err(anyhow!("Unknown action {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_are_taken_from_links_and_checked() {
        for (text, host) in [
            ("example.com", Some("example.com")),
            ("https://example.com:8080/path?q=1", Some("example.com")),
            ("::1", Some("::1")),
            ("a b", None),
            ("-n 5 & calc", None),
            ("", None),
        ] {
            assert_eq!(host_of(text), host, "{text}");
        }
    }

    #[test]
    fn opening_a_port_keeps_the_selected_listener() {
        let me = std::process::id();
        let a = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let b = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        for socket in [&a, &b] {
            let port = socket.local_addr().unwrap().port();
            assert_eq!(port_target(&format!("{me}:{port}")).unwrap(), (me, port));
            assert_eq!(
                local_url(me, port),
                Some(format!("http://localhost:{port}"))
            );
        }
        let port = b.local_addr().unwrap().port();
        drop(b);
        assert_eq!(local_url(me, port), None);
        assert!(!accepts_localhost(&"192.168.1.2".parse().unwrap()));
    }

    #[test]
    fn a_bound_port_is_listed_with_this_process() {
        let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = socket.local_addr().unwrap().port();
        let me = std::process::id();
        let found = listeners()
            .into_iter()
            .find(|listener| listener.port == port && listener.pid == me)
            .expect("the bound port is listed");
        assert_eq!(found.address, IpAddr::V4(Ipv4Addr::LOCALHOST));
        assert!(process_names().contains_key(&me));

        let socket = std::net::TcpListener::bind("[::1]:0").unwrap();
        let port = socket.local_addr().unwrap().port();
        let found = listeners()
            .into_iter()
            .find(|listener| listener.port == port && listener.pid == me)
            .expect("the bound IPv6 port is listed");
        assert_eq!(found.address, IpAddr::V6(Ipv6Addr::LOCALHOST));
    }

    #[test]
    fn profile_values_are_unescaped() {
        let xml = "<keyMaterial>a&amp;b&lt;c</keyMaterial><protected>false</protected>";
        assert_eq!(xml_value(xml, "keyMaterial").as_deref(), Some("a&b<c"));
        assert_eq!(xml_value(xml, "missing"), None);
    }

    #[test]
    fn loopback_answers_ping() {
        assert!(matches!(ping("127.0.0.1"), Ok(ExecOutcome::ShowPreview(_))));
    }
}
