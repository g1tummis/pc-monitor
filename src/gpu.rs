//! Graphics cards without NVIDIA's library: usage and memory from Windows, as Task Manager shows them.
use crate::{pdh, sensors::Gpu};
use std::collections::HashMap;
use windows::Win32::Graphics::Dxgi::*;

const NVIDIA: u32 = 0x10DE;

struct Adapter {
    name: String,
    /// Written the way the performance counters name it
    luid: String,
    dedicated: u64,
    shared: u64,
}

pub struct WindowsGpus {
    adapters: Vec<Adapter>,
    query: pdh::Query,
    engines: Option<pdh::Counter>,
    dedicated: Option<pdh::Counter>,
    shared: Option<pdh::Counter>,
}

impl WindowsGpus {
    /// None if there is nothing to watch. NVIDIA cards are left out when NVML already covers them.
    pub fn new(skip_nvidia: bool) -> Option<Self> {
        let adapters = adapters(skip_nvidia);
        if adapters.is_empty() {
            return None;
        }
        let query = pdh::Query::new()?;
        let s = Self {
            adapters,
            engines: query.add(r"\GPU Engine(*)\Utilization Percentage"),
            dedicated: query.add(r"\GPU Adapter Memory(*)\Dedicated Usage"),
            shared: query.add(r"\GPU Adapter Memory(*)\Shared Usage"),
            query,
        };
        s.query.collect();
        Some(s)
    }

    pub fn read(&self) -> Vec<Gpu> {
        self.query.collect();
        let all = |c: Option<pdh::Counter>| c.map(|c| c.values()).unwrap_or_default();
        let (engines, dedicated, shared) = (all(self.engines), all(self.dedicated), all(self.shared));
        self.adapters
            .iter()
            .map(|a| {
                // Graphics built into the processor have almost no memory of their own and borrow the PC's.
                let own = a.dedicated >= 512 << 20;
                Gpu {
                    name: a.name.clone(),
                    usage: busiest_engine(&engines, &a.luid).map(|u| u.round() as u32),
                    mem_used: memory(if own { &dedicated } else { &shared }, &a.luid),
                    mem_total: if own { a.dedicated } else { a.shared },
                    ..Default::default()
                }
            })
            .collect()
    }
}

fn adapters(skip_nvidia: bool) -> Vec<Adapter> {
    let mut out: Vec<Adapter> = vec![];
    let Ok(factory) = (unsafe { CreateDXGIFactory1::<IDXGIFactory1>() }) else { return out };
    for i in 0.. {
        let Ok(d) = (unsafe { factory.EnumAdapters1(i).and_then(|a| a.GetDesc1()) }) else { break };
        let software = d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0;
        let luid = format!("luid_0x{:08x}_0x{:08x}", d.AdapterLuid.HighPart, d.AdapterLuid.LowPart);
        if software || (skip_nvidia && d.VendorId == NVIDIA) || out.iter().any(|a| a.luid == luid) {
            continue;
        }
        let end = d.Description.iter().position(|c| *c == 0).unwrap_or(d.Description.len());
        out.push(Adapter {
            name: String::from_utf16_lossy(&d.Description[..end]).trim().to_string(),
            luid,
            dedicated: d.DedicatedVideoMemory as u64,
            shared: d.SharedSystemMemory as u64,
        });
    }
    out
}

/// Adds up every program's share of each engine, then takes the busiest engine.
/// Instances look like `pid_1234_luid_0x00000000_0x0000C5D5_phys_0_eng_0_engtype_3D`.
fn busiest_engine(values: &[(String, f64)], luid: &str) -> Option<f64> {
    let mut engines: HashMap<String, f64> = HashMap::new();
    for (name, v) in values {
        let name = name.to_lowercase();
        if let Some(at) = name.find(luid) {
            *engines.entry(name[at..].to_string()).or_default() += v;
        }
    }
    engines.into_values().reduce(f64::max).map(|v| v.clamp(0.0, 100.0))
}

fn memory(values: &[(String, f64)], luid: &str) -> u64 {
    values.iter().filter(|(n, _)| n.to_lowercase().starts_with(luid)).map(|(_, v)| *v as u64).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_is_the_busiest_engine_across_programs() {
        let v = |n: &str, x| (n.to_string(), x);
        let values = [
            v("pid_1_luid_0x00000000_0x0000C5D5_phys_0_eng_0_engtype_3D", 30.0),
            v("pid_2_luid_0x00000000_0x0000C5D5_phys_0_eng_0_engtype_3D", 25.0),
            v("pid_2_luid_0x00000000_0x0000C5D5_phys_0_eng_1_engtype_Copy", 40.0),
            v("pid_2_luid_0x00000000_0x0000AAAA_phys_0_eng_0_engtype_3D", 90.0),
        ];
        assert_eq!(busiest_engine(&values, "luid_0x00000000_0x0000c5d5"), Some(55.0));
        assert_eq!(busiest_engine(&values, "luid_0x00000000_0x00000001"), None);
    }

    /// Prints this PC's cards: cargo test -- --ignored --nocapture
    #[test]
    #[ignore]
    fn this_pc() {
        let g = WindowsGpus::new(false).expect("a graphics card");
        std::thread::sleep(std::time::Duration::from_secs(1));
        println!("{:#?}", g.read());
    }
}
