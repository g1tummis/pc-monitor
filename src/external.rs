//! Extra sensors shared by MSI Afterburner and HWiNFO, listed under "Every sensor" if they happen to be running.
//! Nothing else in the app depends on them.
use windows::Win32::{Foundation::CloseHandle, System::Memory::*};
use windows::core::HSTRING;

#[derive(Debug, Clone, PartialEq)]
pub struct Reading {
    pub group: String,
    pub name: String,
    pub value: f64,
    pub unit: String,
}

/// Copies a named shared-memory block, so parsing never touches memory another program can change.
fn copy_shared(name: &str) -> Option<Vec<u8>> {
    unsafe {
        let map = OpenFileMappingW(FILE_MAP_READ.0, false, &HSTRING::from(name)).ok()?;
        let view = MapViewOfFile(map, FILE_MAP_READ, 0, 0, 0);
        let mut out = None;
        if !view.Value.is_null() {
            let mut info = MEMORY_BASIC_INFORMATION::default();
            if VirtualQuery(Some(view.Value), &mut info, size_of_val(&info)) != 0 {
                let len = info.RegionSize.min(32 << 20);
                out = Some(std::slice::from_raw_parts(view.Value as *const u8, len).to_vec());
            }
            let _ = UnmapViewOfFile(view);
        }
        let _ = CloseHandle(map);
        out
    }
}

fn u32_at(b: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(o..o.checked_add(4)?)?.try_into().ok()?))
}

/// Zero-terminated Latin-1 text (these programs use the Windows code page, e.g. for the degree sign).
fn text(b: &[u8], o: usize, len: usize) -> String {
    b.get(o..o + len)
        .map(|s| s.iter().take_while(|c| **c != 0).map(|c| *c as char).collect::<String>())
        .unwrap_or_default()
        .trim()
        .to_string()
}

fn signature(b: &[u8], sig: &[u8; 4]) -> bool {
    let mut rev = *sig;
    rev.reverse();
    b.get(..4).is_some_and(|s| s == sig || s == rev)
}

pub fn afterburner() -> Vec<Reading> {
    copy_shared("MAHMSharedMemory").and_then(|b| parse_afterburner(&b)).unwrap_or_default()
}

fn parse_afterburner(b: &[u8]) -> Option<Vec<Reading>> {
    if !signature(b, b"MAHM") {
        return None;
    }
    let (header, count, size) = (u32_at(b, 8)? as usize, u32_at(b, 12)? as usize, u32_at(b, 16)? as usize);
    let mut out = vec![];
    for i in 0..count.min(1024) {
        let o = header + i * size;
        let Some(raw) = u32_at(b, o + 1300) else { break };
        let value = f32::from_bits(raw);
        // FLT_MAX means "no data".
        if value.is_finite() && value < 1e30 {
            out.push(Reading {
                group: "MSI Afterburner".into(),
                name: text(b, o, 260),
                unit: text(b, o + 260, 260),
                value: value as f64,
            });
        }
    }
    Some(out)
}

pub fn hwinfo() -> Vec<Reading> {
    copy_shared(r"Global\HWiNFO_SENS_SM2").and_then(|b| parse_hwinfo(&b)).unwrap_or_default()
}

fn parse_hwinfo(b: &[u8]) -> Option<Vec<Reading>> {
    if !signature(b, b"HWiS") {
        return None;
    }
    let f = |o| u32_at(b, o).map(|v| v as usize);
    let (s_off, s_size, s_count) = (f(20)?, f(24)?, f(28)?);
    let (r_off, r_size, r_count) = (f(32)?, f(36)?, f(40)?);
    let mut out = vec![];
    for i in 0..r_count.min(8192) {
        let o = r_off + i * r_size;
        let Some(v) = b.get(o + 284..o + 292) else { break };
        let sensor = u32_at(b, o + 4)? as usize;
        out.push(Reading {
            group: if sensor < s_count { text(b, s_off + sensor * s_size + 136, 128) } else { "Other".into() },
            name: text(b, o + 140, 128),
            unit: text(b, o + 268, 16),
            value: f64::from_le_bytes(v.try_into().unwrap()),
        });
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(b: &mut [u8], o: usize, v: u32) {
        b[o..o + 4].copy_from_slice(&v.to_le_bytes());
    }

    #[test]
    fn afterburner_skips_missing_values() {
        let mut b = vec![0u8; 32 + 2 * 1324];
        b[..4].copy_from_slice(b"MHAM");
        put(&mut b, 8, 32);
        put(&mut b, 12, 2);
        put(&mut b, 16, 1324);
        b[32..47].copy_from_slice(b"CPU temperature");
        put(&mut b, 32 + 1300, 61.5f32.to_bits());
        put(&mut b, 32 + 1324 + 1300, f32::MAX.to_bits());
        let r = parse_afterburner(&b).unwrap();
        assert_eq!(r.len(), 1);
        assert_eq!((r[0].name.as_str(), r[0].value), ("CPU temperature", 61.5));
        assert!(parse_afterburner(&b[..20]).unwrap().is_empty());
    }
}
