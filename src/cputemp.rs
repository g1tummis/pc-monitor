//! Processor temperature and power, read from the chip through the PawnIO driver.
//! Needs PawnIO installed (https://pawnio.eu) and administrator rights.
use std::ffi::{CStr, c_void};
use std::time::Instant;
use windows::Win32::{
    Foundation::*,
    System::{LibraryLoader::*, Threading::*},
};
use windows::core::{HRESULT, HSTRING, PCSTR, s, w};

// Signed modules from https://github.com/namazso/PawnIO.Modules 0.2.12 (LGPL-2.1, see assets/pawnio/COPYING).
const AMD: &[u8] = include_bytes!("../assets/pawnio/AMDFamily17.bin");
const INTEL: &[u8] = include_bytes!("../assets/pawnio/IntelMSR.bin");

#[derive(Default, Debug, Clone, Copy, PartialEq)]
pub enum State {
    /// Not a processor this can read.
    #[default]
    Unsupported,
    NotInstalled,
    NeedsAdmin,
    Failed,
    Working,
}

type Open = unsafe extern "system" fn(*mut *mut c_void) -> HRESULT;
type Load = unsafe extern "system" fn(*mut c_void, *const u8, usize) -> HRESULT;
type Execute = unsafe extern "system" fn(*mut c_void, PCSTR, *const u64, usize, *mut u64, usize, *mut usize) -> HRESULT;
type Close = unsafe extern "system" fn(*mut c_void) -> HRESULT;

struct Driver {
    handle: *mut c_void,
    execute: Execute,
    close: Close,
    /// Shared by hardware tools so they don't interrupt each other's reads.
    bus: Option<HANDLE>,
}

impl Drop for Driver {
    fn drop(&mut self) {
        unsafe {
            let _ = (self.close)(self.handle);
            if let Some(m) = self.bus {
                let _ = CloseHandle(m);
            }
        }
    }
}

impl Driver {
    fn open(module: &[u8]) -> Result<Self, State> {
        let dir = std::env::var("ProgramFiles").unwrap_or_else(|_| r"C:\Program Files".into());
        let path = format!(r"{dir}\PawnIO\PawnIOLib.dll");
        if !std::path::Path::new(&path).exists() {
            return Err(State::NotInstalled);
        }
        unsafe {
            let lib = LoadLibraryW(&HSTRING::from(path)).map_err(|_| State::Failed)?;
            let get = |name| GetProcAddress(lib, name).ok_or(State::Failed);
            // Signatures from PawnIOLib.h.
            let open: Open = std::mem::transmute(get(s!("pawnio_open"))?);
            let load: Load = std::mem::transmute(get(s!("pawnio_load"))?);
            let execute: Execute = std::mem::transmute(get(s!("pawnio_execute"))?);
            let close: Close = std::mem::transmute(get(s!("pawnio_close"))?);

            let mut handle = std::ptr::null_mut();
            let r = open(&mut handle);
            if r == E_ACCESSDENIED {
                return Err(State::NeedsAdmin);
            }
            r.ok().map_err(|_| State::Failed)?;
            let d = Self { handle, execute, close, bus: CreateMutexW(None, false, w!(r"Global\Access_PCI")).ok() };
            load(d.handle, module.as_ptr(), module.len()).ok().map_err(|_| State::Failed)?;
            Ok(d)
        }
    }

    fn call(&self, function: &CStr, input: u64) -> Option<u64> {
        let (mut out, mut got) = (0u64, 0usize);
        let r =
            unsafe { (self.execute)(self.handle, PCSTR(function.as_ptr().cast()), &input, 1, &mut out, 1, &mut got) };
        (r.is_ok() && got == 1).then_some(out)
    }

    fn msr(&self, register: u64) -> Option<u64> {
        self.call(c"ioctl_read_msr", register)
    }

    fn smn(&self, address: u64) -> Option<u32> {
        let m = self.bus?;
        let wait = unsafe { WaitForSingleObject(m, 50) };
        if wait != WAIT_OBJECT_0 && wait != WAIT_ABANDONED {
            return None; // another tool is reading; try again next second
        }
        let v = self.call(c"ioctl_read_smn", address);
        let _ = unsafe { ReleaseMutex(m) };
        v.map(|v| v as u32)
    }
}

pub struct Sensor {
    pub state: State,
    driver: Option<Driver>,
    intel: bool,
    amd_offset: f32,
    energy: Option<(u32, Instant)>,
}

impl Sensor {
    pub fn new(cpu: &str) -> Self {
        let intel = cpu.contains("Intel");
        let amd = ["Ryzen", "EPYC", "Athlon"].iter().any(|n| cpu.contains(n));
        let mut s = Self {
            state: if intel || amd { State::NotInstalled } else { State::Unsupported },
            driver: None,
            intel,
            amd_offset: amd_offset(cpu),
            energy: None,
        };
        s.connect();
        s
    }

    /// Safe to call again, so installing the driver takes effect while the app is open.
    pub fn connect(&mut self) {
        if self.driver.is_some() || self.state == State::Unsupported {
            return;
        }
        match Driver::open(if self.intel { INTEL } else { AMD }) {
            Ok(d) => {
                self.driver = Some(d);
                self.state = State::Working;
            }
            Err(e) => self.state = e,
        }
    }

    pub fn temperature(&self) -> Option<f32> {
        let d = self.driver.as_ref()?;
        let t = if self.intel {
            intel_temp(d.msr(0x1A2)?, d.msr(0x1B1)?)
        } else {
            amd_temp(d.smn(0x59800)?) + self.amd_offset
        };
        (1.0..130.0).contains(&t).then_some(t)
    }

    /// Average watts since the last call.
    pub fn watts(&mut self) -> Option<f32> {
        let d = self.driver.as_ref()?;
        let (unit, counter) = if self.intel { (0x606, 0x611) } else { (0xC001_0299, 0xC001_029B) };
        let joules = 0.5f64.powi((d.msr(unit)? >> 8 & 0x1F) as i32);
        let now = (d.msr(counter)? as u32, Instant::now());
        let (old, at) = self.energy.replace(now)?;
        let w = now.0.wrapping_sub(old) as f64 * joules / (now.1 - at).as_secs_f64().max(0.001);
        (w > 0.0 && w < 1500.0).then_some(w as f32)
    }
}

/// Early Ryzens report a value raised by a fixed amount.
fn amd_offset(cpu: &str) -> f32 {
    let has = |names: &[&str]| names.iter().any(|n| cpu.contains(n));
    if has(&["1600X", "1700X", "1800X"]) {
        -20.0
    } else if has(&["Threadripper 19", "Threadripper 29"]) {
        -27.0
    } else if has(&["2700X"]) {
        -10.0
    } else {
        0.0
    }
}

/// THM_TCON_CUR_TMP: eighths of a degree in the top 11 bits, on a scale that may start at -49.
fn amd_temp(raw: u32) -> f32 {
    let t = (raw >> 21) as f32 * 0.125;
    if raw & 0x80000 != 0 || raw & 0x30000 == 0x30000 { t - 49.0 } else { t }
}

/// Intel reports how far the chip is below its limit.
fn intel_temp(target: u64, status: u64) -> f32 {
    (target >> 16 & 0xFF) as f32 - (status >> 16 & 0x7F) as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_registers() {
        assert_eq!(amd_temp(480 << 21), 60.0);
        assert_eq!(amd_temp((872 << 21) | 0x80000), 60.0);
        assert_eq!(intel_temp(100 << 16, 0x8000_0000 | 45 << 16), 55.0);
        assert_eq!(amd_offset("AMD Ryzen 7 5800XT 8-Core Processor"), 0.0);
        assert_eq!(amd_offset("AMD Ryzen 7 2700X Eight-Core Processor"), -10.0);
    }
}
