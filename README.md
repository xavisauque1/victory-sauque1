# VIctory-sauque1

A fork of **VIctory**, a compatibility layer that runs an Xbox Series title natively on Windows 11 from files the user supplies.

## The goal
A stable 30 fps or more without ray tracing, then as high a frame rate and as low frame times as the PC allows, tuned on AMD RDNA 3 hardware (tested on an **AMD Radeon RX 7800 XT 16 GB** with **Ryzen 7 5800X** and **48 GB DDR4 RAM**).

The way there is porting and optimizing the translation layer: reducing CPU/GPU synchronization overhead, coalescing memory transfers, and pre-translating shaders ahead of time into a versioned store kept between builds. Ray tracing stays optional and off by default. After frame rate stability, the focus is visual integrity: fixing texture pop-in, asset streaming, and indoor/outdoor lighting consistency.

> **Disclaimer:** This repository contains no game files, code, or assets. You need your own legal copy of the title. It is not affiliated with or endorsed by the game's developer or publisher.

---

## Where it stands (2026-11-27)
The measurements and observations below come from a Windows 11 PC with an **AMD Ryzen 7 5800X**, **48 GB DDR4 RAM**, **NVMe SSD storage**, and an **AMD Radeon RX 7800 XT (16 GB VRAM, RDNA 3)** with ray tracing off:

| Scenario / Metric | Current Status & Observations |
| :--- | :--- |
| **Prologue & Open World Stability** | Full prologue (~28 min) and extended coastal/urban open-world runs completed with zero GPU device removals once the RDNA 3 driver shader cache is warmed up. |
| **Daylight Exterior, Water & Foliage** | Clean rendering across ocean reflections, distant bridges, palm foliage, shadows, UI/map, and mobile phone screens. |
| **Streaming & Pop-in Mitigation** | Increased staging budget (192 MiB for 16 GB VRAM), extended host RAM retention (`ram_idle_for = 300s`), and larger heap pools prevent repetitive `MakeResident` evictions and cut texture queue backlogs. |
| **Translated Shaders** | **25,782** of 25,985 shaders translated and cached in ~35 s on NVMe (`203` unsupported geometry/data-only containers skipped). |
| **Memory Footprint** | ~20–30 GB system RAM used; 16 GB VRAM holds active textures and render targets cleanly. |

---

## What is different in this fork (`victory-sauque1`)
Building on top of the upstream RDNA 3 / RX 7900 XTX tree, this branch includes incremental stability and CPU-overhead improvements:
- **Reactive parallel `sync_heaps`:** Lowered `SYNC_PARALLEL_MIN` to 4 pages with thread-local scan buffers (`SCAN_BUF`) to eliminate repetitive 64 KiB zero-allocations per page.
- **Fast `relay_card_back` filtering:** Replaced per-frame 43k linear scans and binary searches with direct `partition_point` range lookups over flagged pieces.
- **Tuned 16 GB VRAM / 48 GB RAM budgets:** Raised `staging_budget_per_frame` to 192 MiB (`> 12 GiB` VRAM), `room_percent` to 94%, `ram_idle_for` to 300 s (`> 16 GiB` free RAM), and enlarged staging/spare block pools.
- **Deduplicated & pooled texture read-back (`texback`) + lock-free pipeline workers (`pipeline/make.rs`):** Reliable water buoyancy and background PSO compilation without blocking the main thread.

---

## Key switches & environment variables

| Switch | What it does |
| :--- | :--- |
| `VICTORY_PORT_CONSTANTS=1` | The title's 174 MB constants heap is read by the card where the title writes it: no uploads, no fills. |
| `VICTORY_PORT_DESCRIPTORS=1` | Patches descriptor-table stores to report written slots instead of scanning ~600,000 slots per frame. |
| `VICTORY_PORT_CBV=1` | Translated shaders read constant buffers in place as raw bytes. |
| `VICTORY_PORT_GUARD=1` | Shared write-guard lock per 64 KiB block while submission planning runs alongside. |
| `VICTORY_PORT_JOURNAL=1` | Splits heap journal notes into 64 parts with independent locks to cut submit-thread waits. |
| `--console series-s` | Uses the Series S profile (1080p output, lower GPU time, softer image). |
| `VICTORY_OUTPUT=1920x1080` | Forces the title to render at 1080p under the Series X profile. |
| `VICTORY_FRAME_INTERVAL_MS=16.667` | Unlocks frame pacing above 30 fps while keeping the game clock accurate. |
| `VICTORY_TEXTURE_STORE=1` | Keeps converted textures cached between runs. |
| `VICTORY_KBM_GTA=1` | Optional GTA V PC-style keyboard & mouse mapping (`F2` or `~` toggles mouse-look). |

---

## How to run it

### Prerequisites
- Windows 10/11 x64
- CPU with AVX2 support
- DirectX 12 Ultimate GPU (Shader Model 6.6 + Mesh Shaders)
- [Rust toolchain](https://rustup.rs/) + MSVC Build Tools
- NVMe SSD strongly recommended for `game_dir` and `cache_dir`
- Your own dump of the title (`game_scarlett_master.exe`)

### Quick Start (Clone, Build & Run)

1. **Clone the repository and create your local config:**
   git clone https://github.com/xavisauque1/victory-sauque1.git
   cd victory-sauque1
   copy victory.example.toml victory.toml

   Open `victory.toml` and point `game_dir`, `cache_dir`, and `data_dir` to folders **outside** this repository.

2. **Build in Release mode:**
   cargo build --release

3. **Pre-translate shaders (first time only, ~35 s on NVMe):**
   .\target\release\victory.exe shaders

4. **Launch the title directly:**
   .\target\release\victory.exe run "D:\Path\To\Your\Dump\game_scarlett_master.exe" --execute

*(Alternatively, you can use `scripts\play.ps1 -Exe <path_to_exe>` or `-Safe` if troubleshooting).*

---

## Credits
This project stands on the work of the upstream VIctory community and contributors:
- **VIctory** by Marvisak and contributors: loader, runtime services, D3D12 backend, and shader recompiler.
- **fxceless/victory-fork**: upstream fork base and pull requests.
- **avatarmanz/VIctory-7900XTX**: RDNA 3 / RX 7900 XTX optimizations and documentation.
- **DexNom/VIctory**: ray tracing fixes, cube gradients, sparse textures, and FSR bridge.
- **Belobug/VIctory-Belobug-AMD**: ambient light settling, pipeline workers, and work by romainhedouin.
- **FQY55kai/ZJOU-VICTORY**, **myokex/victory-amd** (with Spexivus, joroyt, tightfall, and Joshua Odom), **Geckomacabre**, and **cxy0072019-sketch** (texture read-back).
