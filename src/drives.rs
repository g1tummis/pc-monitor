//! Drive model, temperature and health, asked of the drive itself.
use windows::Win32::{
    Foundation::{CloseHandle, HANDLE},
    Storage::FileSystem::*,
    System::{IO::DeviceIoControl, Ioctl::*},
};
use windows::core::HSTRING;

#[derive(Default, Debug, Clone)]
pub struct Details {
    pub model: String,
    pub temp: Option<f32>,
    pub health: Option<Health>,
}

#[derive(Default, Debug, Clone)]
pub struct Health {
    pub warning: bool,
    pub life_used: u8,
    pub written_tb: f64,
    pub read_tb: f64,
    pub hours_on: u64,
    pub power_cycles: u64,
}

struct Device(HANDLE);
impl Drop for Device {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

impl Device {
    fn open(index: u32) -> Option<Self> {
        let path = HSTRING::from(format!(r"\\.\PhysicalDrive{index}"));
        // No read or write access requested: enough for queries, and needs no admin rights.
        unsafe {
            CreateFileW(&path, 0, FILE_SHARE_READ | FILE_SHARE_WRITE, None, OPEN_EXISTING, Default::default(), None)
        }
        .ok()
        .map(Device)
    }

    fn query(&self, input: &[u32]) -> Option<Vec<u8>> {
        let mut out = vec![0u8; 1024];
        let mut got = 0u32;
        unsafe {
            DeviceIoControl(
                self.0,
                IOCTL_STORAGE_QUERY_PROPERTY,
                Some(input.as_ptr().cast()),
                size_of_val(input) as u32,
                Some(out.as_mut_ptr().cast()),
                out.len() as u32,
                Some(&mut got),
                None,
            )
        }
        .ok()?;
        out.truncate(got as usize);
        Some(out)
    }
}

pub fn read(index: u32) -> Details {
    let Some(dev) = Device::open(index) else { return Details::default() };
    Details {
        model: dev.query(&[StorageDeviceProperty.0 as u32, 0, 0]).map(|b| model(&b)).unwrap_or_default(),
        temp: dev
            .query(&[StorageDeviceTemperatureProperty.0 as u32, 0, 0])
            .filter(|b| b.len() >= 28 && u16::from_le_bytes([b[12], b[13]]) > 0)
            .map(|b| i16::from_le_bytes([b[26], b[27]]) as f32)
            .filter(|t| (1.0..150.0).contains(t)),
        health: dev.nvme_health(),
    }
}

fn model(b: &[u8]) -> String {
    let at = b.get(16..20).map(|x| u32::from_le_bytes(x.try_into().unwrap()) as usize);
    match at.and_then(|o| b.get(o..)) {
        Some(s) if at != Some(0) => {
            String::from_utf8_lossy(s.split(|c| *c == 0).next().unwrap_or(&[])).trim().to_string()
        }
        _ => String::new(),
    }
}

impl Device {
    fn nvme_health(&self) -> Option<Health> {
        const HEADER: usize = 8;
        const PROTOCOL_DATA: usize = 40;
        // STORAGE_PROPERTY_QUERY followed by STORAGE_PROTOCOL_SPECIFIC_DATA and room for the log.
        let mut q = [0u32; (HEADER + PROTOCOL_DATA + 512) / 4];
        q[0] = StorageDeviceProtocolSpecificProperty.0 as u32;
        q[2] = 3; // NVMe
        q[3] = 2; // log page
        q[4] = 2; // SMART / health
        q[6] = PROTOCOL_DATA as u32;
        q[7] = 512;
        let out = self.query(&q)?;
        let log = out.get(HEADER + PROTOCOL_DATA..HEADER + PROTOCOL_DATA + 512)?;
        let num = |o: usize| u64::from_le_bytes(log[o..o + 8].try_into().unwrap());
        // One "data unit" is 512,000 bytes.
        let tb = |o: usize| num(o) as f64 * 512_000.0 / 1e12;
        (num(128) > 0 || num(112) > 0).then(|| Health {
            warning: log[0] != 0,
            life_used: log[5],
            read_tb: tb(32),
            written_tb: tb(48),
            power_cycles: num(112),
            hours_on: num(128),
        })
    }
}
