//! GET /links/ports：合并系统枚举、Windows SERIALCOMM 与手输。
//! `available` 只表示名字来自枚举来源，不是打开结果，更不是设备在线。手输恒为 false。
//! Windows 注册表只读，不打开 COM 句柄。读取失败时降级为其余来源，并留下诊断。

use std::collections::HashSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortSource {
    System,
    WindowsSerialcomm,
    Manual,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkPort {
    pub name: String,
    pub description: String,
    pub source: PortSource,
    pub available: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortCatalog {
    pub ports: Vec<LinkPort>,
    pub diagnostics: Vec<String>,
}

/// 按名字去重（不区分大小写）。优先级 system > SERIALCOMM > manual。
/// 输出按来源分组，组内保持输入顺序。空白名字不进入目录。
pub fn merge_ports(
    system: &[(String, String)],
    serialcomm: &[String],
    manual: &[String],
) -> Vec<LinkPort> {
    let mut seen = HashSet::new();
    let mut ports = Vec::new();
    for (name, description) in system {
        push_unique(
            &mut ports,
            &mut seen,
            name,
            description.clone(),
            PortSource::System,
            true,
        );
    }
    for name in serialcomm {
        push_unique(
            &mut ports,
            &mut seen,
            name,
            String::new(),
            PortSource::WindowsSerialcomm,
            true,
        );
    }
    for name in manual {
        push_unique(
            &mut ports,
            &mut seen,
            name,
            String::new(),
            PortSource::Manual,
            false,
        );
    }
    ports
}

/// 把两路读取结果合并。失败的一路记入诊断，并用空列表降级，不中断另一路。
pub fn assemble_ports(
    system: Result<&[(String, String)], &str>,
    serialcomm: Result<&[String], &str>,
    manual: &[String],
) -> PortCatalog {
    let mut diagnostics = Vec::new();
    let empty_system = Vec::new();
    let empty_serial = Vec::new();
    let system_ports = match system {
        Ok(ports) => ports,
        Err(message) => {
            diagnostics.push(format!("系统串口枚举失败: {message}"));
            &empty_system
        }
    };
    let serial_ports = match serialcomm {
        Ok(ports) => ports,
        Err(message) => {
            diagnostics.push(format!("SERIALCOMM 读取失败: {message}"));
            &empty_serial
        }
    };
    PortCatalog {
        ports: merge_ports(system_ports, serial_ports, manual),
        diagnostics,
    }
}

pub fn list_ports(manual: &[String]) -> Vec<LinkPort> {
    catalog_ports(manual).ports
}

/// 合并端口目录与 ingest 持有态；只读枚举，不打开串口句柄。
pub fn list_ports_with_held(
    held_keys: &HashSet<String>,
    held_endpoints: &[String],
    manual: &[String],
) -> Vec<(LinkPort, bool)> {
    let catalog = catalog_ports(manual);
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for port in catalog.ports {
        let key = normalize_port_name(&port.name);
        seen.insert(key.clone());
        let held = held_keys.contains(&key);
        out.push((port, held));
    }
    for endpoint in held_endpoints {
        let key = normalize_port_name(endpoint);
        if seen.contains(&key) {
            continue;
        }
        seen.insert(key);
        out.push((
            LinkPort {
                name: endpoint.clone(),
                description: String::new(),
                source: PortSource::System,
                available: false,
            },
            true,
        ));
    }
    out.sort_by(|left, right| left.0.name.cmp(&right.0.name));
    out
}

pub fn normalize_port_name(name: &str) -> String {
    name.trim().to_ascii_uppercase()
}

pub fn catalog_ports(manual: &[String]) -> PortCatalog {
    let system = match serialport::available_ports() {
        Ok(ports) => Ok(ports
            .into_iter()
            .map(|port| (port.port_name, String::new()))
            .collect::<Vec<_>>()),
        Err(error) => Err(error.to_string()),
    };
    let serialcomm = read_windows_serialcomm();
    assemble_ports(
        system.as_deref().map_err(String::as_str),
        serialcomm.as_deref().map_err(String::as_str),
        manual,
    )
}

/// 当前平台是否读取 SERIALCOMM。非 Windows 不编造端口名。
pub fn serialcomm_scope() -> &'static str {
    #[cfg(windows)]
    {
        "windows-registry-readonly"
    }
    #[cfg(not(windows))]
    {
        "unsupported-platform"
    }
}

#[cfg(windows)]
pub fn read_windows_serialcomm() -> Result<Vec<String>, String> {
    read_serialcomm_key()
}

#[cfg(not(windows))]
pub fn read_windows_serialcomm() -> Result<Vec<String>, String> {
    Ok(Vec::new())
}

fn push_unique(
    ports: &mut Vec<LinkPort>,
    seen: &mut HashSet<String>,
    name: &str,
    description: String,
    source: PortSource,
    available: bool,
) {
    if name.trim().is_empty() {
        return;
    }
    if !seen.insert(name.to_ascii_lowercase()) {
        return;
    }
    ports.push(LinkPort {
        name: name.to_string(),
        description,
        source,
        available,
    });
}

#[cfg(windows)]
fn read_serialcomm_key() -> Result<Vec<String>, String> {
    use std::os::windows::ffi::OsStringExt;

    const HKEY_LOCAL_MACHINE: isize = 0x8000_0002u32 as isize;
    const KEY_READ: u32 = 0x20019;
    const ERROR_SUCCESS: i32 = 0;
    const ERROR_NO_MORE_ITEMS: i32 = 259;
    const REG_SZ: u32 = 1;

    #[link(name = "advapi32")]
    extern "system" {
        fn RegOpenKeyExW(
            key: isize,
            sub_key: *const u16,
            options: u32,
            desired: u32,
            result: *mut isize,
        ) -> i32;
        fn RegEnumValueW(
            key: isize,
            index: u32,
            name: *mut u16,
            name_len: *mut u32,
            reserved: *mut u32,
            value_type: *mut u32,
            data: *mut u8,
            data_len: *mut u32,
        ) -> i32;
        fn RegCloseKey(key: isize) -> i32;
    }

    let sub_key: Vec<u16> = "HARDWARE\\DEVICEMAP\\SERIALCOMM"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut key = 0isize;
    let opened =
        unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, sub_key.as_ptr(), 0, KEY_READ, &mut key) };
    if opened != ERROR_SUCCESS {
        return Err(format!("RegOpenKeyExW 返回 {opened}"));
    }
    let mut names = Vec::new();
    let mut index = 0u32;
    loop {
        let mut name_buf = [0u16; 256];
        let mut name_len = name_buf.len() as u32;
        let mut value_type = 0u32;
        let mut data = [0u8; 512];
        let mut data_len = data.len() as u32;
        let enumerated = unsafe {
            RegEnumValueW(
                key,
                index,
                name_buf.as_mut_ptr(),
                &mut name_len,
                std::ptr::null_mut(),
                &mut value_type,
                data.as_mut_ptr(),
                &mut data_len,
            )
        };
        if enumerated == ERROR_NO_MORE_ITEMS {
            break;
        }
        if enumerated != ERROR_SUCCESS {
            unsafe { RegCloseKey(key) };
            return Err(format!("RegEnumValueW 返回 {enumerated}"));
        }
        index = index.saturating_add(1);
        if value_type != REG_SZ || data_len < 2 {
            continue;
        }
        let words = (data_len as usize) / 2;
        let mut units = vec![0u16; words];
        for (slot, unit) in units.iter_mut().enumerate() {
            let offset = slot * 2;
            *unit = u16::from_le_bytes([data[offset], data[offset + 1]]);
        }
        let end = units
            .iter()
            .position(|unit| *unit == 0)
            .unwrap_or(units.len());
        let name = std::ffi::OsString::from_wide(&units[..end])
            .to_string_lossy()
            .trim()
            .to_string();
        if !name.is_empty() {
            names.push(name);
        }
    }
    unsafe { RegCloseKey(key) };
    Ok(names)
}
