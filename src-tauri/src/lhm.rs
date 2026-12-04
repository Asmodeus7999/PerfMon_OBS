// ─────────────────────────────────────────────────────────────────────────────
// lhm.rs — LibreHardwareMonitor data reader (dual-mode)
//
// Supports two modes for reading hardware sensor data:
//
//   1. **Sidecar mode** (preferred): Reads JSON lines from the bundled
//      lhm-sidecar.exe process via stdout. This is the zero-config path —
//      no separate LHM installation needed.
//
//   2. **Web server mode** (fallback): Connects to LHM's built-in HTTP
//      JSON endpoint at http://localhost:8085/data.json. Used when the
//      sidecar is unavailable or the user prefers running LHM standalone.
//
// Both modes produce the same LhmNode tree, so the downstream sensor
// mapping logic is shared.
// ─────────────────────────────────────────────────────────────────────────────

use serde::Deserialize;
use std::collections::HashMap;
use std::io::BufRead;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use crate::{SensorEntry, GpuInfo};

const SIDECAR_RETRY_COOLDOWN: Duration = Duration::from_secs(5);

#[derive(Deserialize, Debug, Clone)]
pub struct LhmNode {
    #[serde(rename = "Text")]
    pub text: String,
    #[serde(rename = "Value")]
    pub value: String,
    #[serde(rename = "Type")]
    pub type_name: Option<String>,
    #[serde(rename = "HardwareId")]
    pub hardware_id: Option<String>,
    #[serde(default)]
    #[serde(rename = "Children")]
    pub children: Vec<LhmNode>,
}

// ── Sidecar data source ──────────────────────────────────────────────────────

/// Manages the lhm-sidecar.exe child process and reads JSON lines from stdout.
struct SidecarSource {
    _child: Child,
    rx: mpsc::Receiver<String>,
    latest_line: Option<String>,
}

#[cfg(target_os = "windows")]
fn ensure_pawnio_installed(exe_dir: &std::path::Path) {
    use std::os::windows::process::CommandExt;

    let pf = std::env::var_os("ProgramFiles")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(r"C:\Program Files"));
    if pf.join("PawnIO").join("uninstall.exe").exists() {
        return;
    }

    let setup_path = exe_dir.join("PawnIO_setup.exe");
    if !setup_path.exists() {
        println!("[LHM] PawnIO driver not detected and PawnIO_setup.exe not found; CPU sensors may be unavailable.");
        return;
    }

    println!("[LHM] PawnIO driver not detected; installing silently...");
    match Command::new(&setup_path)
        .args(["-install", "-silent"])
        .creation_flags(0x08000000) // CREATE_NO_WINDOW
        .status()
    {
        Ok(status) if status.success() => println!("[LHM] PawnIO installed successfully."),
        Ok(status) => println!("[LHM] PawnIO_setup.exe exited with status: {}", status),
        Err(e) => println!("[LHM] Failed to run PawnIO_setup.exe: {}", e),
    }
}

impl SidecarSource {
    fn spawn() -> Option<Self> {
        // Locate the sidecar binary next to our own executable
        let exe_dir = std::env::current_exe().ok()?.parent()?.to_path_buf();
        let sidecar_path = exe_dir.join("lhm-sidecar.exe");

        if !sidecar_path.exists() {
            println!("[LHM] Sidecar not found at: {}", sidecar_path.display());
            return None;
        }

        #[cfg(target_os = "windows")]
        ensure_pawnio_installed(&exe_dir);

        println!("[LHM] Launching sidecar: {}", sidecar_path.display());

        #[cfg(target_os = "windows")]
        let child = {
            use std::os::windows::process::CommandExt;
            Command::new(&sidecar_path)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .stdin(Stdio::null())
                .creation_flags(0x08000000) // CREATE_NO_WINDOW
                .spawn()
        };

        #[cfg(not(target_os = "windows"))]
        let child = Command::new(&sidecar_path)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .stdin(Stdio::null())
            .spawn();

        let mut child = match child {
            Ok(c) => c,
            Err(e) => {
                println!("[LHM] Failed to spawn sidecar: {}", e);
                return None;
            }
        };

        crate::job::kill_on_exit(&child); // die with us, even if we crash or are killed

        let stdout = child.stdout.take()?;
        let stderr = child.stderr.take();

        // Channel for passing JSON lines from the reader thread
        let (tx, rx) = mpsc::channel::<String>();

        // Stdout reader thread — reads JSON lines and sends them via channel
        std::thread::spawn(move || {
            let reader = std::io::BufReader::new(stdout);
            for line in reader.lines() {
                match line {
                    Ok(l) if !l.trim().is_empty() => {
                        if tx.send(l).is_err() {
                            break; // receiver dropped
                        }
                    }
                    Err(_) => break,
                    _ => {}
                }
            }
        });

        // Stderr reader thread — forwards sidecar logs to our console
        if let Some(stderr) = stderr {
            std::thread::spawn(move || {
                let reader = std::io::BufReader::new(stderr);
                for line in reader.lines() {
                    match line {
                        Ok(l) => println!("{}", l),
                        Err(_) => break,
                    }
                }
            });
        }

        Some(Self {
            _child: child,
            rx,
            latest_line: None,
        })
    }

    /// Drain the channel and keep only the most recent JSON line.
    fn poll(&mut self) -> PollStatus<'_> {
        loop {
            match self.rx.try_recv() {
                Ok(line) => self.latest_line = Some(line),
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.latest_line = None;
                    return PollStatus::Disconnected;
                }
            }
        }
        match self.latest_line.as_deref() {
            Some(line) => PollStatus::Line(line),
            None => PollStatus::Empty,
        }
    }
}

enum PollStatus<'a> {
    Line(&'a str),
    Empty,
    Disconnected,
}

impl Drop for SidecarSource {
    fn drop(&mut self) {
        let _ = self._child.kill();
    }
}

// ── Web server data source (existing fallback) ──────────────────────────────

fn fetch_from_web_server() -> Option<LhmNode> {
    let res = ureq::get("http://localhost:8085/data.json")
        .timeout(std::time::Duration::from_millis(2000))
        .call()
        .ok()?;
    res.into_json().ok()
}

// ── Public reader ────────────────────────────────────────────────────────────

pub struct LhmReader {
    sidecar: Option<SidecarSource>,
    last_spawn_attempt: Option<Instant>,
}

unsafe impl Send for LhmReader {}
unsafe impl Sync for LhmReader {}

impl LhmReader {
    pub fn new() -> Self {
        Self {
            sidecar: None,
            last_spawn_attempt: None,
        }
    }

    pub fn get_data(&mut self) -> Option<(Vec<SensorEntry>, Vec<GpuInfo>)> {
        // Try sidecar first
        if let Some(root) = self.try_sidecar() {
            return Self::parse_tree(root);
        }

        // Fall back to web server
        if let Some(root) = fetch_from_web_server() {
            return Self::parse_tree(root);
        }

        None
    }

    fn try_sidecar(&mut self) -> Option<LhmNode> {
        // Spawn (or respawn after cooldown) if no sidecar is currently running
        if self.sidecar.is_none()
            && self
                .last_spawn_attempt
                .map_or(true, |t| t.elapsed() >= SIDECAR_RETRY_COOLDOWN)
        {
            self.last_spawn_attempt = Some(Instant::now());
            self.sidecar = SidecarSource::spawn();
        }

        let sidecar = self.sidecar.as_mut()?;
        match sidecar.poll() {
            PollStatus::Line(line) => serde_json::from_str::<LhmNode>(line).ok(),
            PollStatus::Empty => None,
            PollStatus::Disconnected => {
                println!("[LHM] Sidecar disconnected; will attempt restart.");
                self.sidecar = None;
                None
            }
        }
    }

    // ── Shared tree → sensor mapping (unchanged from original) ───────────────

    fn parse_tree(root: LhmNode) -> Option<(Vec<SensorEntry>, Vec<GpuInfo>)> {
        let mut entries = Vec::new();
        let mut gpus = HashMap::new();
        let mut gpu_id_map: HashMap<String, u32> = HashMap::new();

        // Recursively search the JSON tree for Sensors
        // Queue holds: (Node, Current Hardware ID, Current Hardware Name)
        let mut queue = Vec::new();
        for child in root.children.iter().rev() {
            queue.push((child, child.hardware_id.clone(), child.text.clone()));
        }

        let mut cpu_clock_values: Vec<f32> = Vec::new();

        while let Some((node, mut hw_id, mut hw_name)) = queue.pop() {
            // If this node represents hardware, update the tracked hw_id
            if node.hardware_id.is_some() {
                hw_id = node.hardware_id.clone();
                hw_name = node.text.clone();
            }

            // Check if this node is a Sensor (has a Type) and has a known hardware parent
            if let (Some(t), Some(hid)) = (&node.type_name, &hw_id) {
                let lower_hid = hid.to_lowercase();
                let lower_name = node.text.to_lowercase();
                
                let is_gpu = lower_hid.contains("gpu");
                let is_cpu = lower_hid.contains("cpu");
                let is_ram = lower_hid.contains("ram") || lower_hid.contains("vram");

                let mut gpu_idx = 0xFFFFFFFF;
                if is_gpu {
                    let next_idx = gpu_id_map.len() as u32;
                    let idx = *gpu_id_map.entry(hid.clone()).or_insert(next_idx);

                    gpu_idx = idx;
                    gpus.entry(idx).or_insert_with(|| GpuInfo {
                        index: idx as usize,
                        device: hw_name.clone(),
                        family: "Unknown".to_string(),
                        vram_gb: crate::sysinfo::get_dedicated_vram_gb(idx as usize, &hw_name),
                    });
                }

                // Map LHM node to the numeric SRC id the frontend expects (see state.js)
                let src_id = if is_gpu {
                    match t.as_str() {
                        "Temperature" if lower_name.contains("memory") || lower_name.contains("vram") => Some(0x02),
                        "Temperature" if lower_name.contains("core") || lower_name == "gpu" || (lower_name.contains("gpu") && !lower_name.contains("hot spot") && !lower_name.contains("hotspot") && !lower_name.contains("soc")) => Some(0x00),
                        "Clock"       if lower_name.contains("memory") || lower_name.contains("vram") => Some(0x22),
                        "Clock"       if lower_name.contains("core") || lower_name == "gpu" || (lower_name.contains("gpu") && !lower_name.contains("shader") && !lower_name.contains("video")) => Some(0x20),
                        "Load"        if lower_name.contains("memory") => Some(0x32),
                        "Load"        if lower_name.contains("core") || lower_name == "d3d 3d" || lower_name == "gpu" || (lower_name.contains("gpu") && !lower_name.contains("video") && !lower_name.contains("copy")) => Some(0x30),
                        "SmallData" | "Data" if (lower_name == "gpu memory used" || lower_name.contains("dedicated memory used") || lower_name.contains("memory used")) && !lower_name.contains("shared") => Some(0x31),
                        "Power"       if lower_name.contains("package") || lower_name.contains("gpu power") || lower_name.contains("total") => Some(0x61),
                        _ => None
                    }
                } else if is_cpu {
                    match t.as_str() {
                        "Temperature" if lower_name.contains("package") || lower_name.contains("core average") => Some(0x80),
                        "Load"        if lower_name.contains("total") => Some(0x90),
                        "Power"       if lower_name.contains("package") => Some(0x100),
                        "Clock"       if lower_name.contains("core #") => {
                            // Collect all core clocks for averaging later
                            if let Some(val) = node.value.replace(',', ".").split_whitespace().next().and_then(|s| s.parse::<f32>().ok()) {
                                cpu_clock_values.push(val);
                            }
                            None // Don't emit individual cores
                        },
                        _ => None
                    }
                } else if is_ram && !lower_hid.contains("vram") {
                    match t.as_str() {
                        "Data" if lower_name == "used memory" || lower_name == "memory used" || lower_name == "memory" => Some(0x91),
                        _ => None
                    }
                } else {
                    None
                };

                if let Some(id) = src_id {
                    let units = match t.as_str() {
                        "Temperature" => "°C",
                        "Load" => "%",
                        "Clock" => "MHz",
                        "Power" => "W",
                        "Data" => "GB",
                        "SmallData" => "MB",
                        _ => ""
                    }.to_string();

                    // Parse the numeric part of the Value string (e.g. "45.0 °C" -> 45.0)
                    let parsed_val = node.value
                        .replace(',', ".") 
                        .split_whitespace()
                        .next()
                        .and_then(|s| s.parse::<f32>().ok());

                    if let Some(mut final_value) = parsed_val {
                        let mut final_units = units;

                        if (id == 0x91 || id == 0x31) && t == "Data" {
                            // LHM web server outputs RAM in GB; the frontend expects MB.
                            final_value *= 1024.0;
                            final_units = "MB".to_string();
                        }

                        entries.push(SensorEntry {
                            name: node.text.clone(),
                            units: final_units,
                            value: Some((final_value * 100.0).round() / 100.0),
                            gpu: gpu_idx,
                            src_id: id,
                        });
                    }
                }
            }

            // Queue children for processing in natural forward order
            for child in node.children.iter().rev() {
                queue.push((child, hw_id.clone(), hw_name.clone()));
            }
        }

        // Average all CPU core clocks and emit a single entry
        if !cpu_clock_values.is_empty() {
            let avg = cpu_clock_values.iter().sum::<f32>() / cpu_clock_values.len() as f32;
            entries.push(SensorEntry {
                name: "CPU Clock (avg)".to_string(),
                units: "MHz".to_string(),
                value: Some((avg * 100.0).round() / 100.0),
                gpu: 0xFFFFFFFF,
                src_id: 0xA0,
            });
        }

        let mut gpu_infos: Vec<GpuInfo> = gpus.into_values().collect();
        gpu_infos.sort_by_key(|g| g.index);

        Some((entries, gpu_infos))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sensor(text: &str, value: &str, type_name: &str) -> LhmNode {
        LhmNode {
            text: text.to_string(),
            value: value.to_string(),
            type_name: Some(type_name.to_string()),
            hardware_id: None,
            children: Vec::new(),
        }
    }

    fn group(text: &str, children: Vec<LhmNode>) -> LhmNode {
        LhmNode {
            text: text.to_string(),
            value: String::new(),
            type_name: None,
            hardware_id: None,
            children,
        }
    }

    fn hw(text: &str, id: &str, children: Vec<LhmNode>) -> LhmNode {
        LhmNode {
            text: text.to_string(),
            value: String::new(),
            type_name: None,
            hardware_id: Some(id.to_string()),
            children,
        }
    }

    #[test]
    fn multi_gpu_ids_do_not_collide() {
        let root = group(
            "Sensor",
            vec![
                hw(
                    "AMD Radeon(TM) Graphics",
                    "/gpu-amd/0",
                    vec![group("Load", vec![sensor("GPU Core", "12.0 %", "Load")])],
                ),
                hw(
                    "NVIDIA GeForce RTX 4070",
                    "/gpu-nvidia/0",
                    vec![group("Load", vec![sensor("GPU Core", "95.0 %", "Load")])],
                ),
            ],
        );

        let (entries, gpus) = LhmReader::parse_tree(root).unwrap();
        assert_eq!(gpus.len(), 2);
        assert_eq!(gpus[0].index, 0);
        assert_eq!(gpus[0].device, "AMD Radeon(TM) Graphics");
        assert_eq!(gpus[1].index, 1);
        assert_eq!(gpus[1].device, "NVIDIA GeForce RTX 4070");
        assert_eq!(entries[0].gpu, 0);
        assert_eq!(entries[1].gpu, 1);
    }

    #[test]
    fn parses_locale_commas_gb_to_mb_and_cpu_clock_avg() {
        let root = group(
            "Sensor",
            vec![
                hw(
                    "Intel Core i7",
                    "/intelcpu/0",
                    vec![
                        group("Temperature", vec![sensor("CPU Package", "62,5 °C", "Temperature")]),
                        group(
                            "Clock",
                            vec![
                                sensor("CPU Core #1", "4000,0 MHz", "Clock"),
                                sensor("CPU Core #2", "4200,0 MHz", "Clock"),
                            ],
                        ),
                    ],
                ),
                hw(
                    "Generic Memory",
                    "/ram",
                    vec![group("Data", vec![sensor("Memory Used", "8.0 GB", "Data")])],
                ),
                hw(
                    "Missing",
                    "/gpu-nvidia/0",
                    vec![group("Temperature", vec![sensor("GPU Core", "- -", "Temperature")])],
                ),
            ],
        );

        let (entries, _) = LhmReader::parse_tree(root).unwrap();
        let cpu_temp = entries.iter().find(|e| e.src_id == 0x80).unwrap();
        assert_eq!(cpu_temp.value, Some(62.5));

        let cpu_clk = entries.iter().find(|e| e.src_id == 0xA0).unwrap();
        assert_eq!(cpu_clk.value, Some(4100.0));

        let ram = entries.iter().find(|e| e.src_id == 0x91).unwrap();
        assert_eq!(ram.units, "MB");
        assert_eq!(ram.value, Some(8192.0));

        assert!(entries.iter().all(|e| e.src_id != 0x00));
    }
}
