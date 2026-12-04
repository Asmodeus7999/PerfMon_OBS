// ─────────────────────────────────────────────────────────────────────────────
// sysinfo.rs — Windows system information helpers
//
// Static hardware info (CPU name, total RAM, dedicated VRAM) read once from the
// registry / Win32 and cached by lib.rs. VRAM is looked up for the GPUs that
// lhm.rs discovers.
//
// RAM-type detection is omitted — it was only used in a console log, not shown
// in the UI. Can be added later via the `wmi` crate if needed.
// ─────────────────────────────────────────────────────────────────────────────

use serde::Serialize;
use winreg::{enums::*, RegKey};

#[cfg(target_os = "windows")]
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

// ── Public data types ─────────────────────────────────────────────────────────

#[derive(Serialize, Clone, Debug)]
pub struct SystemInfo {
    pub cpu_name: String,
    pub ram_gb: u32,
    pub ram_type: String,
    pub gpus: Vec<crate::GpuInfo>,
}

// ── System info builder ───────────────────────────────────────────────────────

/// Assemble static hardware info from Windows APIs + the GPUs discovered by lhm.rs.
///
/// Called on first poll and again if the cached info has no GPUs but new GPU
/// data has arrived (e.g. integrated GPU detected after initial boot).
pub fn build_system_info(gpu_infos: &[crate::GpuInfo]) -> SystemInfo {
    let cpu_name = get_cpu_name();
    let ram_gb   = get_total_ram_gb();

    println!("[SystemInfo] CPU: {}  |  RAM: {} GB", cpu_name, ram_gb);
    for g in gpu_infos {
        println!(
            "[SystemInfo] GPU[{}]: {}  |  VRAM: {} GB",
            g.index,
            g.device,
            g.vram_gb.map(|v| format!("{:.1}", v)).unwrap_or_else(|| "N/A".into())
        );
    }

    SystemInfo {
        cpu_name,
        ram_gb,
        ram_type: String::new(), // not shown in UI; expand via wmi crate if desired
        gpus: gpu_infos.to_vec(),
    }
}

// ── CPU name ─────────────────────────────────────────────────────────────────

/// Read the CPU brand string from the Windows registry and clean it up.
/// Example: "Intel(R) Core(TM) i9-13900K CPU @ 3.00GHz" → "Intel Core i9-13900K"
pub fn get_cpu_name() -> String {
    let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
    if let Ok(key) = hklm.open_subkey(r"HARDWARE\DESCRIPTION\System\CentralProcessor\0") {
        if let Ok(name) = key.get_value::<String, _>("ProcessorNameString") {
            return clean_cpu_name(name);
        }
    }
    "CPU".to_string()
}

fn clean_cpu_name(name: String) -> String {
    let name = name
        .replace("(R)", "")
        .replace("(r)", "")
        .replace("(TM)", "")
        .replace("(tm)", "")
        .replace("CPU", "");

    // Strip trailing "@ X.XXGHz" clock speed annotation
    let name = if let Some(at_pos) = name.find('@') {
        name[..at_pos].to_string()
    } else {
        name
    };

    // Collapse extra whitespace
    name.split_whitespace().collect::<Vec<_>>().join(" ")
}

// ── Total RAM ─────────────────────────────────────────────────────────────────

/// Return total physical RAM in whole GB (rounded) via GlobalMemoryStatusEx.
pub fn get_total_ram_gb() -> u32 {
    #[cfg(not(target_os = "windows"))]
    return 0;

    #[cfg(target_os = "windows")]
    {
        let mut stat = MEMORYSTATUSEX {
            dwLength:                std::mem::size_of::<MEMORYSTATUSEX>() as u32,
            dwMemoryLoad:            0,
            ullTotalPhys:            0,
            ullAvailPhys:            0,
            ullTotalPageFile:        0,
            ullAvailPageFile:        0,
            ullTotalVirtual:         0,
            ullAvailVirtual:         0,
            ullAvailExtendedVirtual: 0,
        };
        unsafe { GlobalMemoryStatusEx(&mut stat) };
        (stat.ullTotalPhys as f64 / (1024_f64.powi(3))).round() as u32
    }
}

// ── Dedicated VRAM (called from lhm.rs while building GpuInfo) ───────────────

/// Read dedicated VRAM in GB from the Windows display adapter registry key.
///
/// Registry path:
///   HKLM\SYSTEM\CurrentControlSet\Control\Class\{4d36e968-...}\000x
///   HardwareInformation.MemorySize  (REG_BINARY, 8-byte little-endian QWORD)
///
/// Matches `DriverDesc` against `gpu_name` first (since Windows adapter subkey
/// indices depend on driver install order and may not match LHM's index),
/// falling back to `000{adapter_index}` if no `DriverDesc` matches.
pub fn get_dedicated_vram_gb(adapter_index: usize, gpu_name: &str) -> Option<f32> {
    let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
    let class_path = r"SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}";
    let class_key = hklm.open_subkey(class_path).ok()?;

    let target = gpu_name.trim().to_lowercase();
    if !target.is_empty() {
        for subkey_name in class_key.enum_keys().flatten() {
            if subkey_name.len() != 4 || !subkey_name.chars().all(|c| c.is_ascii_digit()) {
                continue;
            }
            if let Ok(subkey) = class_key.open_subkey(&subkey_name) {
                if let Ok(desc) = subkey.get_value::<String, _>("DriverDesc") {
                    let desc_lower = desc.trim().to_lowercase();
                    if !desc_lower.is_empty()
                        && (desc_lower == target
                            || target.contains(&desc_lower)
                            || desc_lower.contains(&target))
                    {
                        if let Some(gb) = read_vram_from_key(&subkey) {
                            return Some(gb);
                        }
                    }
                }
            }
        }
    }

    // Fallback to positional subkey
    let fallback = format!("{:04}", adapter_index);
    let key = class_key.open_subkey(&fallback).ok()?;
    read_vram_from_key(&key)
}

fn read_vram_from_key(key: &RegKey) -> Option<f32> {
    let mem_bytes: Option<u64> = if let Ok(raw_val) = key.get_raw_value("HardwareInformation.MemorySize") {
        let raw = &raw_val.bytes;
        if raw.len() >= 8 {
            let mut buf = [0u8; 8];
            buf.copy_from_slice(&raw[..8]);
            Some(u64::from_le_bytes(buf))
        } else if raw.len() >= 4 {
            let mut buf = [0u8; 4];
            buf.copy_from_slice(&raw[..4]);
            Some(u32::from_le_bytes(buf) as u64)
        } else {
            None
        }
    } else if let Ok(qw) = key.get_value::<u64, _>("HardwareInformation.qwMemorySize") {
        Some(qw)
    } else {
        None
    };

    let bytes = mem_bytes?;
    if bytes == 0 {
        return None;
    }

    // Round to 1 decimal place (e.g. 8.0 GB, 16.0 GB)
    let gb = bytes as f64 / (1024_f64.powi(3));
    Some(((gb * 10.0).round() / 10.0) as f32)
}

#[cfg(test)]
mod tests {
    use super::clean_cpu_name;

    #[test]
    fn strips_trademarks_clock_and_extra_spaces() {
        assert_eq!(
            clean_cpu_name("Intel(R) Core(TM) i9-13900K CPU @ 3.00GHz".to_string()),
            "Intel Core i9-13900K"
        );
        assert_eq!(
            clean_cpu_name("AMD Ryzen 7 7800X3D 8-Core Processor   ".to_string()),
            "AMD Ryzen 7 7800X3D 8-Core Processor"
        );
    }
}
