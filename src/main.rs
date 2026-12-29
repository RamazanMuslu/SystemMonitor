use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        State,
    },
    response::{Html, IntoResponse},
    routing::get,
    Router,
};
use futures_util::{SinkExt, StreamExt};
use pcap::{Capture, Device};
use serde::Serialize;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use sysinfo::{CpuRefreshKind, Disks, MemoryRefreshKind, RefreshKind, System};
use tokio::process::Command;
use tokio::sync::broadcast;
use tokio::time::sleep;

const SERVER_ADDR: &str = "0.0.0.0:8844";
const STORAGES_FILE: &str = "storages.yaml";

#[derive(Serialize)]
struct CpuCoreInfo {
    id: usize,
    usage: f32,
}

#[derive(Serialize)]
struct RamInfo {
    total_gb: f32,
    used_gb: f32,
    usage_percent: f32,
    swap_total_gb: f32,
    swap_used_gb: f32,
    swap_percent: f32,
}

#[derive(Serialize, Clone)]
struct GpuInfo {
    index: usize,
    name: String,
    usage_percent: f32,
    total_vram_mb: u32,
    used_vram_mb: u32,
    temp_c: Option<f32>,
    power_w: Option<f32>,
}

#[derive(Serialize)]
struct DiskInfo {
    name: String,
    mount_point: String,
    total_gb: f32,
    used_gb: f32,
    usage_percent: f32,
}

#[derive(Serialize)]
struct SystemMeta {
    uptime_secs: u64,
    load_1: f64,
    load_5: f64,
    load_15: f64,
}

#[derive(Serialize)]
struct Payload {
    dl: f64,
    ul: f64,
    cpu_name: String,
    cpu_global: f32,
    cpu_cores: Vec<CpuCoreInfo>,
    ram: RamInfo,
    gpus: Vec<GpuInfo>,
    disks: Vec<DiskInfo>,
    meta: SystemMeta,
}

#[tokio::main]
async fn main() {
    // Load configured storage mount points from storages.yaml (default: ["/"])
    let target_mounts = load_storage_units(STORAGES_FILE);
    println!("Tracked storage units: {:?}", target_mounts);

    // 1. Select the network device and start packet capture
    let device = Device::lookup()
        .expect("No network device found!")
        .expect("Could not detect a valid network interface.");
    println!("Target device selected: {}", device.name);

    let mut cap = Capture::from_device(device)
        .expect("Failed to initialize device!")
        .promisc(true)
        .snaplen(65535)
        .timeout(1000)
        .open()
        .expect("Failed to open packet capture session!");

    // 2. Counters (packet thread writes, main task reads and resets)
    let rx_bytes = Arc::new(AtomicU64::new(0));
    let tx_bytes = Arc::new(AtomicU64::new(0));
    let rx_clone = Arc::clone(&rx_bytes);
    let tx_clone = Arc::clone(&tx_bytes);

    std::thread::spawn(move || loop {
        match cap.next_packet() {
            Ok(packet) => {
                let len = packet.header.len as u64;
                if let Ok(value) = etherparse::SlicedPacket::from_ethernet(packet.data) {
                    if let Some(ref net) = value.net {
                        let is_upload = match net {
                            etherparse::NetSlice::Ipv4(v4) => {
                                Ipv4Addr::from(v4.header().source()).is_private()
                            }
                            etherparse::NetSlice::Ipv6(v6) => {
                                Ipv6Addr::from(v6.header().source()).is_loopback()
                            }
                        };
                        if is_upload {
                            tx_clone.fetch_add(len, Ordering::Relaxed);
                        } else {
                            rx_clone.fetch_add(len, Ordering::Relaxed);
                        }
                    }
                }
            }
            Err(pcap::Error::TimeoutExpired) => continue,
            Err(_) => break,
        }
    });

    // 3. Single broadcast channel
    let (chan_tx, _) = broadcast::channel::<String>(16);
    let stats_tx = chan_tx.clone();

    tokio::spawn(async move {
        let mut sys = System::new_with_specifics(
            RefreshKind::new()
                .with_cpu(CpuRefreshKind::everything())
                .with_memory(MemoryRefreshKind::everything()),
        );
        let mut disks_sys = Disks::new_with_refreshed_list();
        let mut last = Instant::now();

        loop {
            sleep(Duration::from_secs(1)).await;
            let elapsed = last.elapsed().as_secs_f64();
            last = Instant::now();

            // Network speed (Mbps)
            let rx = rx_bytes.swap(0, Ordering::Relaxed);
            let tx = tx_bytes.swap(0, Ordering::Relaxed);
            let dl = (rx as f64 * 8.0) / (1_000_000.0 * elapsed);
            let ul = (tx as f64 * 8.0) / (1_000_000.0 * elapsed);

            // CPU, RAM, Disks
            sys.refresh_cpu();
            sys.refresh_memory();
            disks_sys.refresh_list();
            disks_sys.refresh();

            let cpu_name = read_cpu_name(&sys);
            let cpu_global = sys.global_cpu_info().cpu_usage();
            let cpu_cores: Vec<CpuCoreInfo> = sys
                .cpus()
                .iter()
                .enumerate()
                .map(|(i, c)| CpuCoreInfo {
                    id: i,
                    usage: c.cpu_usage(),
                })
                .collect();

            // RAM & Swap
            let total_bytes = sys.total_memory();
            let used_bytes = sys.used_memory();
            let swap_total_bytes = sys.total_swap();
            let swap_used_bytes = sys.used_swap();
            let gb = 1024.0 * 1024.0 * 1024.0;

            let ram = RamInfo {
                total_gb: total_bytes as f32 / gb,
                used_gb: used_bytes as f32 / gb,
                usage_percent: if total_bytes > 0 {
                    (used_bytes as f32 / total_bytes as f32) * 100.0
                } else {
                    0.0
                },
                swap_total_gb: swap_total_bytes as f32 / gb,
                swap_used_gb: swap_used_bytes as f32 / gb,
                swap_percent: if swap_total_bytes > 0 {
                    (swap_used_bytes as f32 / swap_total_bytes as f32) * 100.0
                } else {
                    0.0
                },
            };

            // Only include disks listed in storages.yaml (preserving config order)
            let disks: Vec<DiskInfo> = target_mounts
                .iter()
                .filter_map(|target| {
                    disks_sys
                        .iter()
                        .find(|d| d.mount_point().to_string_lossy() == target.as_str() && d.total_space() > 0)
                        .map(|d| {
                            let total = d.total_space() as f32;
                            let used = (d.total_space().saturating_sub(d.available_space())) as f32;
                            DiskInfo {
                                name: d.name().to_string_lossy().to_string(),
                                mount_point: d.mount_point().to_string_lossy().to_string(),
                                total_gb: total / gb,
                                used_gb: used / gb,
                                usage_percent: (used / total) * 100.0,
                            }
                        })
                })
                .collect();

            // System meta
            let load = System::load_average();
            let meta = SystemMeta {
                uptime_secs: System::uptime(),
                load_1: load.one,
                load_5: load.five,
                load_15: load.fifteen,
            };

            // Multi-GPU details
            let gpus = get_all_gpus().await;

            let payload = Payload {
                dl,
                ul,
                cpu_name,
                cpu_global,
                cpu_cores,
                ram,
                gpus,
                disks,
                meta,
            };

            if let Ok(json) = serde_json::to_string(&payload) {
                let _ = stats_tx.send(json);
            }
        }
    });

    // 4. Web server
    let app = Router::new()
        .route("/", get(index_handler))
        .route("/ws", get(ws_handler))
        .with_state(chan_tx);

    let listener = tokio::net::TcpListener::bind(SERVER_ADDR).await.unwrap();
    println!("\n[!] Monitor ready! Open in browser: http://{}\n", SERVER_ADDR);
    axum::serve(listener, app).await.unwrap();
}

// Parses `storage-units:` list from storages.yaml without extra crates.
// Supports both "- /mnt/SSD1" and "-/mnt/SSD1". Falls back to ["/"] if missing/empty.
fn load_storage_units(path: &str) -> Vec<String> {
    let content = match std::fs::read_to_string(path) {
        Ok(c) => c,
        Err(_) => return vec!["/".to_string()],
    };

    let mut units = Vec::new();
    let mut in_section = false;

    for raw in content.lines() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if line == "storage-units:" || line.starts_with("storage-units:") {
            in_section = true;
            continue;
        }
        if in_section {
            if let Some(rest) = line.strip_prefix('-') {
                let mount = rest.trim().trim_matches('"').trim_matches('\'');
                if !mount.is_empty() {
                    units.push(mount.to_string());
                }
            } else {
                // Another top-level key started
                in_section = false;
            }
        }
    }

    if units.is_empty() {
        vec!["/".to_string()]
    } else {
        units
    }
}

fn read_cpu_name(sys: &System) -> String {
    let from_sysinfo = sys
        .cpus()
        .first()
        .map(|c| c.brand().trim().to_string())
        .unwrap_or_default();

    if !from_sysinfo.is_empty() {
        return from_sysinfo;
    }

    std::fs::read_to_string("/proc/cpuinfo")
        .ok()
        .and_then(|info| {
            info.lines()
                .find(|l| l.starts_with("model name") || l.starts_with("Hardware"))
                .and_then(|l| l.splitn(2, ':').nth(1))
                .map(|v| v.trim().to_string())
        })
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "Unknown CPU".to_string())
}

async fn index_handler() -> impl IntoResponse {
    match tokio::fs::read_to_string("index.html").await {
        Ok(html) => Html(html).into_response(),
        Err(_) => (
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            "Could not read index.html!",
        )
            .into_response(),
    }
}

async fn ws_handler(
    ws: WebSocketUpgrade,
    State(tx): State<broadcast::Sender<String>>,
) -> impl IntoResponse {
    let rx = tx.subscribe();
    ws.on_upgrade(move |socket| handle_socket(socket, rx))
}

async fn handle_socket(socket: WebSocket, mut rx: broadcast::Receiver<String>) {
    let (mut sender, _) = socket.split();
    loop {
        match rx.recv().await {
            Ok(msg) => {
                if sender.send(Message::Text(msg.into())).await.is_err() {
                    break;
                }
            }
            Err(broadcast::error::RecvError::Lagged(_)) => continue,
            Err(_) => break,
        }
    }
}

async fn get_all_gpus() -> Vec<GpuInfo> {
    let mut gpus = Vec::new();
    gpus.extend(query_nvidia_all().await);
    gpus.extend(query_amd_all().await);
    gpus
}

async fn query_nvidia_all() -> Vec<GpuInfo> {
    let out = match Command::new("nvidia-smi")
        .args(&[
            "--query-gpu=index,name,utilization.gpu,memory.used,memory.total,temperature.gpu,power.draw",
            "--format=csv,noheader,nounits",
        ])
        .output()
        .await
    {
        Ok(o) if o.status.success() => o,
        _ => return Vec::new(),
    };

    let s = String::from_utf8_lossy(&out.stdout);
    s.lines()
        .filter_map(|line| {
            let parts: Vec<&str> = line.split(',').map(|p| p.trim()).collect();
            if parts.len() < 7 {
                return None;
            }
            Some(GpuInfo {
                index: parts[0].parse::<usize>().unwrap_or(0),
                name: format!("NVIDIA {}", parts[1]),
                usage_percent: parts[2].parse::<f32>().unwrap_or(0.0),
                used_vram_mb: parts[3].parse::<u32>().unwrap_or(0),
                total_vram_mb: parts[4].parse::<u32>().unwrap_or(0),
                temp_c: parts[5].parse::<f32>().ok(),
                power_w: parts[6].parse::<f32>().ok(),
            })
        })
        .collect()
}

async fn query_amd_all() -> Vec<GpuInfo> {
    let usage_out = match Command::new("rocm-smi")
        .args(&["--showuse", "--csv"])
        .output()
        .await
    {
        Ok(o) if o.status.success() => o,
        _ => return Vec::new(),
    };

    let vram_out = match Command::new("rocm-smi")
        .args(&["--showmeminfo", "vram", "--csv"])
        .output()
        .await
    {
        Ok(o) if o.status.success() => o,
        _ => return Vec::new(),
    };

    let usage_s = String::from_utf8_lossy(&usage_out.stdout);
    let vram_s = String::from_utf8_lossy(&vram_out.stdout);
    let usage_vals = parse_csv_column(&usage_s, "GPU use (%)");
    let total_vals = parse_csv_column(&vram_s, "VRAM Total Memory (B)");
    let used_vals = parse_csv_column(&vram_s, "VRAM Total Used Memory (B)");
    let names = query_amd_product_names().await;

    let mut result = Vec::new();
    for (i, total_str) in total_vals.iter().enumerate() {
        let total_bytes = match total_str.parse::<u64>() {
            Ok(v) if v > 0 => v,
            _ => continue,
        };
        let used_bytes = used_vals
            .get(i)
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0);
        let usage_percent = usage_vals
            .get(i)
            .and_then(|v| v.parse::<f32>().ok())
            .unwrap_or(0.0);
        let name = names
            .get(i)
            .map(|n| format!("AMD {}", n))
            .unwrap_or_else(|| format!("AMD GPU #{}", i));

        result.push(GpuInfo {
            index: i,
            name,
            usage_percent,
            total_vram_mb: (total_bytes / (1024 * 1024)) as u32,
            used_vram_mb: (used_bytes / (1024 * 1024)) as u32,
            temp_c: None,
            power_w: None,
        });
    }
    result
}

async fn query_amd_product_names() -> Vec<String> {
    let out = match Command::new("rocm-smi")
        .args(&["--showproductname"])
        .output()
        .await
    {
        Ok(o) if o.status.success() => o,
        _ => return Vec::new(),
    };

    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|line| line.contains("Card series"))
        .filter_map(|line| line.split(':').last())
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
        .collect()
}

fn parse_csv_column(csv: &str, column: &str) -> Vec<String> {
    let mut lines = csv.lines();
    let header: Vec<&str> = match lines.next() {
        Some(h) => h.split(',').map(|c| c.trim()).collect(),
        None => return Vec::new(),
    };
    let idx = match header.iter().position(|h| *h == column) {
        Some(i) => i,
        None => return Vec::new(),
    };
    lines
        .filter_map(|row| row.split(',').nth(idx).map(|v| v.trim().to_string()))
        .collect()
}