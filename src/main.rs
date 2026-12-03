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
use sysinfo::{CpuRefreshKind, MemoryRefreshKind, RefreshKind, System};
use tokio::process::Command;
use tokio::sync::broadcast;
use tokio::time::sleep;

const SERVER_ADDR: &str = "0.0.0.0:8844";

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
}

#[derive(Serialize)]
struct GpuInfo {
    name: String,
    usage_percent: f32,
    total_vram_mb: u32,
    used_vram_mb: u32,
}

// Single WebSocket message: network speed (dl/ul) + hardware data together
#[derive(Serialize)]
struct Payload {
    dl: f64,
    ul: f64,
    cpu_name: String,
    cpu_global: f32,
    cpu_cores: Vec<CpuCoreInfo>,
    ram: RamInfo,
    gpu: GpuInfo,
}

#[tokio::main]
async fn main() {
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
            // A timeout on a quiet network is normal; keep the thread alive
            Err(pcap::Error::TimeoutExpired) => continue,
            Err(_) => break,
        }
    });

    // 3. Single broadcast channel: every second, prepares network + hardware data and sends it to everyone
    let (chan_tx, _) = broadcast::channel::<String>(16);
    let stats_tx = chan_tx.clone();

    tokio::spawn(async move {
        let mut sys = System::new_with_specifics(
            RefreshKind::new()
                .with_cpu(CpuRefreshKind::everything())
                .with_memory(MemoryRefreshKind::everything()),
        );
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

            // CPU
            sys.refresh_cpu();
            sys.refresh_memory();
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

            // RAM (bytes -> GB)
            let total_bytes = sys.total_memory();
            let used_bytes = sys.used_memory();
            let gb = 1024.0 * 1024.0 * 1024.0;
            let ram = RamInfo {
                total_gb: total_bytes as f32 / gb,
                used_gb: used_bytes as f32 / gb,
                usage_percent: if total_bytes > 0 {
                    (used_bytes as f32 / total_bytes as f32) * 100.0
                } else {
                    0.0
                },
            };

            // GPU (vendor tools, first one that responds wins)
            let gpu = get_gpu_details().await;

            let payload = Payload {
                dl,
                ul,
                cpu_name,
                cpu_global,
                cpu_cores,
                ram,
                gpu,
            };

            if let Ok(json) = serde_json::to_string(&payload) {
                // An error is returned when there are no subscribers; this is normal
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

// Reads the CPU model name. sysinfo's brand is empty on some machines
// (common on ARM and some VMs), so fall back to /proc/cpuinfo.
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

// Home page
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

// WebSocket: each client subscribes to the broadcast channel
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

async fn get_gpu_details() -> GpuInfo {
    if let Some(info) = query_nvidia().await {
        return info;
    }
    if let Some(info) = query_amd().await {
        return info;
    }

    GpuInfo {
        name: "Unknown / No GPU".to_string(),
        usage_percent: 0.0,
        total_vram_mb: 0,
        used_vram_mb: 0,
    }
}

// NVIDIA: nvidia-smi
async fn query_nvidia() -> Option<GpuInfo> {
    let out = Command::new("nvidia-smi")
        .args(&[
            "--query-gpu=name,utilization.gpu,memory.used,memory.total",
            "--format=csv,noheader,nounits",
        ])
        .output()
        .await
        .ok()?;

    if !out.status.success() {
        return None;
    }

    let s = String::from_utf8_lossy(&out.stdout);
    let line = s.lines().next()?;
    let parts: Vec<&str> = line.split(',').map(|p| p.trim()).collect();
    if parts.len() < 4 {
        return None;
    }

    Some(GpuInfo {
        name: format!("NVIDIA {}", parts[0]),
        usage_percent: parts[1].parse::<f32>().unwrap_or(0.0),
        used_vram_mb: parts[2].parse::<u32>().unwrap_or(0),
        total_vram_mb: parts[3].parse::<u32>().unwrap_or(0),
    })
}

// AMD: rocm-smi (Linux)
async fn query_amd() -> Option<GpuInfo> {
    let usage_out = Command::new("rocm-smi")
        .args(&["--showuse", "--csv"])
        .output()
        .await
        .ok()?;
    if !usage_out.status.success() {
        return None;
    }

    let vram_out = Command::new("rocm-smi")
        .args(&["--showmeminfo", "vram", "--csv"])
        .output()
        .await
        .ok()?;
    if !vram_out.status.success() {
        return None;
    }

    let usage_s = String::from_utf8_lossy(&usage_out.stdout);
    let usage_percent = parse_csv_value(&usage_s, "GPU use (%)")
        .and_then(|v| v.parse::<f32>().ok())
        .unwrap_or(0.0);

    let vram_s = String::from_utf8_lossy(&vram_out.stdout);
    let total_bytes = parse_csv_value(&vram_s, "VRAM Total Memory (B)")
        .and_then(|v| v.parse::<u64>().ok())?;
    let used_bytes = parse_csv_value(&vram_s, "VRAM Total Used Memory (B)")
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0);

    // Product name is optional: fall back to a generic label if it can't be read
    let name = query_amd_product_name()
        .await
        .map(|n| format!("AMD {}", n))
        .unwrap_or_else(|| "AMD GPU".to_string());

    Some(GpuInfo {
        name,
        usage_percent,
        total_vram_mb: (total_bytes / (1024 * 1024)) as u32,
        used_vram_mb: (used_bytes / (1024 * 1024)) as u32,
    })
}

// Reads the card series (e.g. "Radeon RX 6800 XT") from rocm-smi.
// Output lines look like: "GPU[0]    : Card series:    Radeon RX 6800 XT"
async fn query_amd_product_name() -> Option<String> {
    let out = Command::new("rocm-smi")
        .args(&["--showproductname"])
        .output()
        .await
        .ok()?;
    if !out.status.success() {
        return None;
    }

    let s = String::from_utf8_lossy(&out.stdout);
    s.lines()
        .find(|line| line.contains("Card series"))
        .and_then(|line| line.split(':').last())
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
}

// Reads a value from rocm-smi CSV output by column name.
// Expected format: header line, then one data line per GPU.
fn parse_csv_value(csv: &str, column: &str) -> Option<String> {
    let mut lines = csv.lines();
    let header: Vec<&str> = lines.next()?.split(',').map(|h| h.trim()).collect();
    let idx = header.iter().position(|h| *h == column)?;
    let row = lines.next()?;
    row.split(',').nth(idx).map(|v| v.trim().to_string())
}