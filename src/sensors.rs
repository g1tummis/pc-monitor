//! Gathers every reading into one `Snapshot`, once a second.
use crate::{cputemp, drives, external, external::Reading, fps, gpu, pdh, smbios};
use nvml_wrapper::{
    Nvml,
    enum_wrappers::device::{Clock, PcieUtilCounter, TemperatureSensor},
};
use std::collections::{BTreeMap, HashMap};
use sysinfo::{Disks, Networks, Pid, ProcessRefreshKind, ProcessesToUpdate, System};
use windows::Win32::{Graphics::Gdi::*, UI::WindowsAndMessaging::*};

#[derive(Default, Debug, Clone)]
pub struct Snapshot {
    pub tick: u64,
    pub fps: Option<Fps>,
    /// The frame counter is working, even if no game is open.
    pub fps_available: bool,
    pub cpu: Cpu,
    pub mem: Mem,
    pub gpus: Vec<Gpu>,
    pub drives: Vec<Drive>,
    pub net: Net,
    pub top_cpu: Vec<(String, f32)>,
    pub top_mem: Vec<(String, u64)>,
    pub sensors: Vec<Reading>,
    pub info: Info,
}

#[derive(Debug, Clone)]
pub struct Fps {
    pub app: String,
    pub rate: fps::Rate,
}

#[derive(Default, Debug, Clone)]
pub struct Cpu {
    pub usage: f32,
    pub mhz: f32,
    pub temp: Option<f32>,
    pub watts: Option<f32>,
    /// Whether we can read the temperature ourselves
    pub driver: cputemp::State,
    /// (usage %, MHz) for each thread
    pub threads: Vec<(f32, f32)>,
}

#[derive(Default, Debug, Clone)]
pub struct Mem {
    pub used: u64,
    pub total: u64,
    pub committed: u64,
    pub commit_limit: u64,
}

#[derive(Default, Debug, Clone)]
pub struct Gpu {
    pub name: String,
    pub usage: Option<u32>,
    pub temp: Option<u32>,
    pub core_mhz: Option<u32>,
    pub max_mhz: Option<u32>,
    pub mem_mhz: Option<u32>,
    pub mem_used: u64,
    pub mem_total: u64,
    pub watts: Option<f32>,
    pub watt_limit: Option<f32>,
    pub fans: Vec<u32>,
    pub encoder: Option<u32>,
    pub decoder: Option<u32>,
    pub pcie: Option<(u32, u32)>,
    pub pcie_rx_kb: Option<u32>,
    pub pcie_tx_kb: Option<u32>,
}

#[derive(Default, Debug, Clone)]
pub struct Drive {
    pub index: u32,
    pub active: f32,
    pub read: f64,
    pub write: f64,
    pub latency_ms: f64,
    pub details: drives::Details,
    pub volumes: Vec<Volume>,
}

#[derive(Default, Debug, Clone)]
pub struct Volume {
    pub letter: String,
    pub used: u64,
    pub total: u64,
}

#[derive(Default, Debug, Clone)]
pub struct Net {
    pub down: f64,
    pub up: f64,
    pub total_down: u64,
    pub total_up: u64,
}

#[derive(Default, Debug, Clone)]
pub struct Info {
    pub cpu_name: String,
    pub cores: usize,
    pub base_mhz: f32,
    pub firmware: smbios::Firmware,
    pub windows: String,
    pub screen: String,
    pub driver: String,
    pub uptime: u64,
    pub processes: u64,
    pub threads: u64,
}

struct Counters {
    query: pdh::Query,
    cpu_use: Option<pdh::Counter>,
    cpu_perf: Option<pdh::Counter>,
    committed: Option<pdh::Counter>,
    commit_limit: Option<pdh::Counter>,
    disk_idle: Option<pdh::Counter>,
    disk_read: Option<pdh::Counter>,
    disk_write: Option<pdh::Counter>,
    disk_latency: Option<pdh::Counter>,
    processes: Option<pdh::Counter>,
    threads: Option<pdh::Counter>,
}

impl Counters {
    fn new() -> Option<Self> {
        let q = pdh::Query::new()?;
        let c = Self {
            cpu_use: q.add(r"\Processor Information(*)\% Processor Utility"),
            cpu_perf: q.add(r"\Processor Information(*)\% Processor Performance"),
            committed: q.add(r"\Memory\Committed Bytes"),
            commit_limit: q.add(r"\Memory\Commit Limit"),
            disk_idle: q.add(r"\PhysicalDisk(*)\% Idle Time"),
            disk_read: q.add(r"\PhysicalDisk(*)\Disk Read Bytes/sec"),
            disk_write: q.add(r"\PhysicalDisk(*)\Disk Write Bytes/sec"),
            disk_latency: q.add(r"\PhysicalDisk(*)\Avg. Disk sec/Transfer"),
            processes: q.add(r"\System\Processes"),
            threads: q.add(r"\System\Threads"),
            query: q,
        };
        c.query.collect();
        Some(c)
    }
}

pub struct Collector {
    pub snap: Snapshot,
    /// Also take the slower readings that only the details view shows
    pub detailed: bool,
    sys: System,
    disks: Option<Disks>,
    nets: Option<Networks>,
    counters: Option<Counters>,
    nvml: Option<Nvml>,
    other_gpus: Option<gpu::WindowsGpus>,
    cpu_sensor: cputemp::Sensor,
    details: HashMap<u32, drives::Details>,
    game: Option<u32>,
    /// CPU milliseconds used so far, by (process id, start time)
    cpu_time: HashMap<(u32, u64), u64>,
    cpu_time_at: std::time::Instant,
    last: std::time::Instant,
}

fn all(c: Option<pdh::Counter>) -> Vec<(String, f64)> {
    c.map(|c| c.values()).unwrap_or_default()
}
fn one(c: Option<pdh::Counter>) -> f64 {
    c.and_then(|c| c.value()).unwrap_or(0.0)
}

impl Collector {
    pub fn new() -> Self {
        fps::start();
        let mut sys = System::new().expect("Windows system information");
        sys.refresh_cpu_all();
        sys.refresh_memory();
        let nvml = Nvml::init().ok();
        let first = sys.cpus().first();
        let info = Info {
            cpu_name: first.map(|c| c.brand().trim().to_string()).unwrap_or_default(),
            base_mhz: first.map(|c| c.frequency() as f32).unwrap_or(0.0),
            cores: System::physical_core_count().unwrap_or(0),
            firmware: smbios::read(),
            windows: System::long_os_version().unwrap_or_default(),
            screen: screen(),
            driver: nvml.as_ref().and_then(|n| n.sys_driver_version().ok()).unwrap_or_default(),
            ..Default::default()
        };
        Self {
            cpu_sensor: cputemp::Sensor::new(&info.cpu_name),
            detailed: true,
            snap: Snapshot { info, ..Default::default() },
            sys,
            disks: Disks::new_with_refreshed_list().ok(),
            nets: Networks::new_with_refreshed_list().ok(),
            counters: Counters::new(),
            other_gpus: gpu::WindowsGpus::new(nvml.as_ref().is_some_and(|n| n.device_count().unwrap_or(0) > 0)),
            nvml,
            details: HashMap::new(),
            game: None,
            cpu_time: HashMap::new(),
            cpu_time_at: std::time::Instant::now(),
            last: std::time::Instant::now(),
        }
    }

    pub fn sample(&mut self) {
        let secs = self.last.elapsed().as_secs_f64().max(0.001);
        self.last = std::time::Instant::now();
        let tick = self.snap.tick;

        self.read_counters(tick);
        self.read_memory();
        self.read_gpus();
        self.read_network(secs);
        if self.detailed {
            self.read_external();
        }
        self.read_cpu_sensor(tick);
        if self.detailed && tick % 2 == 0 {
            self.read_processes();
        }
        self.read_fps();
        self.snap.info.uptime = System::uptime().unwrap_or(0);
        if tick % 10 == 0 {
            self.snap.info.screen = screen();
        }
        self.snap.tick += 1;
    }

    fn read_counters(&mut self, tick: u64) {
        let Some(c) = &self.counters else { return };
        c.query.collect();

        let base = self.snap.info.base_mhz;
        let perf: HashMap<String, f64> = all(c.cpu_perf).into_iter().collect();
        let mhz = |name: &str| perf.get(name).map_or(0.0, |p| *p as f32 / 100.0 * base);
        let mut threads: BTreeMap<(u32, u32), (f32, f32)> = BTreeMap::new();
        for (name, v) in all(c.cpu_use) {
            let usage = v.clamp(0.0, 100.0) as f32;
            if name == "_Total" {
                self.snap.cpu.usage = usage;
                self.snap.cpu.mhz = mhz(&name);
            } else if let Some((Ok(g), Ok(n))) = name.split_once(',').map(|(g, n)| (g.parse(), n.parse())) {
                threads.insert((g, n), (usage, mhz(&name)));
            }
        }
        self.snap.cpu.threads = threads.into_values().collect();

        self.snap.mem.committed = one(c.committed) as u64;
        self.snap.mem.commit_limit = one(c.commit_limit) as u64;
        self.snap.info.processes = one(c.processes) as u64;
        self.snap.info.threads = one(c.threads) as u64;

        if tick % 10 == 0
            && let Some(d) = &mut self.disks
        {
            d.refresh(true);
        }
        let read: HashMap<_, _> = all(c.disk_read).into_iter().collect();
        let write: HashMap<_, _> = all(c.disk_write).into_iter().collect();
        let latency: HashMap<_, _> = all(c.disk_latency).into_iter().collect();
        let mut list = vec![];
        // Instances look like "0 C: E:": the drive number, then the letters on it.
        for (name, idle) in all(c.disk_idle) {
            let mut parts = name.split_whitespace();
            let Some(index) = parts.next().and_then(|n| n.parse().ok()) else { continue };
            if tick % 5 == 0 || !self.details.contains_key(&index) {
                self.details.insert(index, drives::read(index));
            }
            let volumes = parts
                .filter_map(|letter| {
                    let d =
                        self.disks.as_ref()?.iter().find(|d| d.mount_point().to_string_lossy().starts_with(letter))?;
                    Some(Volume {
                        letter: letter.to_string(),
                        total: d.total_space(),
                        used: d.total_space().saturating_sub(d.available_space()),
                    })
                })
                .collect();
            let get = |m: &HashMap<String, f64>| m.get(&name).copied().unwrap_or(0.0);
            list.push(Drive {
                index,
                active: (100.0 - idle).clamp(0.0, 100.0) as f32,
                read: get(&read),
                write: get(&write),
                latency_ms: get(&latency) * 1000.0,
                details: self.details[&index].clone(),
                volumes,
            });
        }
        list.sort_by_key(|d| d.index);
        self.snap.drives = list;
    }

    fn read_memory(&mut self) {
        self.sys.refresh_memory();
        self.snap.mem.total = self.sys.total_memory();
        self.snap.mem.used = self.sys.total_memory().saturating_sub(self.sys.available_memory());
    }

    fn read_gpus(&mut self) {
        let detailed = self.detailed;
        let nvidia =
            self.nvml.iter().flat_map(|n| (0..n.device_count().unwrap_or(0)).filter_map(|i| n.device_by_index(i).ok()));
        self.snap.gpus = nvidia
            .map(|d| {
                let mem = d.memory_info().ok();
                Gpu {
                    name: d.name().unwrap_or_default(),
                    usage: d.utilization_rates().ok().map(|u| u.gpu),
                    temp: d.temperature(TemperatureSensor::Gpu).ok(),
                    core_mhz: d.clock_info(Clock::Graphics).ok(),
                    max_mhz: d.max_clock_info(Clock::Graphics).ok(),
                    mem_mhz: d.clock_info(Clock::Memory).ok(),
                    mem_used: mem.as_ref().map_or(0, |m| m.used),
                    mem_total: mem.as_ref().map_or(0, |m| m.total),
                    watts: d.power_usage().ok().map(|w| w as f32 / 1000.0),
                    watt_limit: d.enforced_power_limit().ok().map(|w| w as f32 / 1000.0),
                    fans: (0..d.num_fans().unwrap_or(0)).filter_map(|f| d.fan_speed(f).ok()).collect(),
                    encoder: d.encoder_utilization().ok().map(|u| u.utilization),
                    decoder: d.decoder_utilization().ok().map(|u| u.utilization),
                    pcie: d.current_pcie_link_gen().ok().zip(d.current_pcie_link_width().ok()),
                    pcie_rx_kb: detailed.then(|| d.pcie_throughput(PcieUtilCounter::Receive).ok()).flatten(),
                    pcie_tx_kb: detailed.then(|| d.pcie_throughput(PcieUtilCounter::Send).ok()).flatten(),
                }
            })
            .chain(self.other_gpus.iter().flat_map(|g| g.read()))
            .collect();
    }

    fn read_network(&mut self, secs: f64) {
        let Some(n) = &mut self.nets else { return };
        n.refresh(true);
        // Virtual adapters repeat the real adapter's traffic, so use the busiest one rather than the sum.
        if let Some((_, d)) = n.iter().max_by_key(|(_, d)| d.total_received() + d.total_transmitted()) {
            self.snap.net = Net {
                down: d.received() as f64 / secs,
                up: d.transmitted() as f64 / secs,
                total_down: d.total_received(),
                total_up: d.total_transmitted(),
            };
        }
    }

    fn read_external(&mut self) {
        self.snap.sensors = external::hwinfo();
        self.snap.sensors.extend(external::afterburner());
    }

    fn read_cpu_sensor(&mut self, tick: u64) {
        if tick % 5 == 0 {
            self.cpu_sensor.connect();
        }
        let cpu = &mut self.snap.cpu;
        cpu.driver = self.cpu_sensor.state;
        cpu.temp = self.cpu_sensor.temperature();
        cpu.watts = self.cpu_sensor.watts();
    }

    fn read_processes(&mut self) {
        self.sys.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing().with_cpu().with_memory(),
        );
        // Measured from CPU time used since the last look; sysinfo's own percentage was far too low.
        let threads = self.snap.cpu.threads.len().max(1) as f32;
        let elapsed_ms = self.cpu_time_at.elapsed().as_secs_f32() * 1000.0;
        self.cpu_time_at = std::time::Instant::now();
        let mut before = std::mem::take(&mut self.cpu_time);
        if elapsed_ms > 5000.0 {
            before.clear(); // the details view was closed, so the last look is out of date
        }
        let mut sum: HashMap<String, (f32, u64)> = HashMap::new();
        for (pid, p) in self.sys.processes() {
            if pid.as_u32() <= 4 {
                continue;
            }
            let e = sum.entry(short_name(&p.name().to_string_lossy())).or_default();
            let (key, spent) = ((pid.as_u32(), p.start_time()), p.accumulated_cpu_time());
            if let Some(old) = before.get(&key) {
                e.0 += spent.saturating_sub(*old) as f32 / elapsed_ms / threads * 100.0;
            }
            self.cpu_time.insert(key, spent);
            e.1 += p.memory();
        }
        let mut cpu: Vec<_> = sum.iter().map(|(n, v)| (n.clone(), v.0)).collect();
        let mut mem: Vec<_> = sum.into_iter().map(|(n, v)| (n, v.1)).collect();
        cpu.sort_by(|a, b| b.1.total_cmp(&a.1));
        mem.sort_by_key(|m| std::cmp::Reverse(m.1));
        cpu.truncate(5);
        mem.truncate(5);
        self.snap.top_cpu = cpu;
        self.snap.top_mem = mem;
    }

    /// Follows the program in front, and stays on the last game while you look at another window.
    fn read_fps(&mut self) {
        let mut front = 0u32;
        unsafe { GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut front)) };
        self.snap.fps_available = fps::running();
        let me = std::process::id();
        let found = [Some(front), self.game]
            .into_iter()
            .flatten()
            .filter(|p| *p != 0 && *p != me)
            .find_map(|p| Some((p, fps::rate(p)?)));
        self.game = found.map(|f| f.0);
        if let Some((pid, _)) = found
            && self.sys.process(Pid::from_u32(pid)).is_none()
        {
            let pid = [Pid::from_u32(pid)];
            self.sys.refresh_processes_specifics(ProcessesToUpdate::Some(&pid), false, ProcessRefreshKind::nothing());
        }
        self.snap.fps = found.map(|(pid, rate)| Fps {
            app: self
                .sys
                .process(Pid::from_u32(pid))
                .map(|p| short_name(&p.name().to_string_lossy()))
                .unwrap_or_else(|| "Current program".into()),
            rate,
        });
    }
}

fn short_name(n: &str) -> String {
    n.strip_suffix(".exe").or_else(|| n.strip_suffix(".EXE")).unwrap_or(n).to_string()
}

fn screen() -> String {
    let mut m = DEVMODEW { dmSize: size_of::<DEVMODEW>() as u16, ..Default::default() };
    if unsafe { EnumDisplaySettingsW(None, ENUM_CURRENT_SETTINGS, &mut m) }.as_bool() {
        format!("{} x {} at {} Hz", m.dmPelsWidth, m.dmPelsHeight, m.dmDisplayFrequency)
    } else {
        String::new()
    }
}
