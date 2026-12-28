//! Motherboard, BIOS and memory-stick details from the firmware tables.
use windows::Win32::System::SystemInformation::*;

#[derive(Default, Debug, Clone)]
pub struct Firmware {
    pub board: String,
    pub bios: String,
    pub sticks: Vec<Stick>,
}

#[derive(Default, Debug, Clone)]
pub struct Stick {
    pub slot: String,
    pub size_gb: f32,
    pub kind: &'static str,
    pub speed: u16,
    pub part: String,
}

pub fn read() -> Firmware {
    let sig = FIRMWARE_TABLE_PROVIDER(u32::from_be_bytes(*b"RSMB"));
    let size = unsafe { GetSystemFirmwareTable(sig, 0, None) } as usize;
    let mut buf = vec![0u8; size];
    let got = unsafe { GetSystemFirmwareTable(sig, 0, Some(&mut buf)) } as usize;
    if got == 0 || got > size { Firmware::default() } else { parse(&buf[8.min(got)..got]) }
}

fn parse(mut t: &[u8]) -> Firmware {
    let mut out = Firmware::default();
    while t.len() >= 4 {
        let (kind, len) = (t[0], t[1] as usize);
        if len < 4 || len > t.len() || kind == 127 {
            break;
        }
        let (s, rest) = t.split_at(len);
        // The strings follow the structure and end with a double zero.
        let end = rest.windows(2).position(|w| w == [0, 0]).unwrap_or(rest.len());
        let strings: Vec<&[u8]> = rest[..end].split(|b| *b == 0).collect();
        let byte = |o: usize| s.get(o).copied().unwrap_or(0);
        let word = |o: usize| u16::from_le_bytes([byte(o), byte(o + 1)]);
        let text = |o: usize| match byte(o) {
            0 => String::new(),
            n => strings.get(n as usize - 1).map(|b| String::from_utf8_lossy(b).trim().to_string()).unwrap_or_default(),
        };
        match kind {
            0 => out.bios = format!("{} ({})", text(5), text(8)),
            2 if out.board.is_empty() => out.board = format!("{} {}", maker(&text(4)), text(5)),
            17 if word(0x0C) != 0 && word(0x0C) != 0xFFFF => {
                let raw = word(0x0C);
                let mb = match raw {
                    0x7FFF => (word(0x1C) as u32 | (word(0x1E) as u32) << 16) as f32,
                    r if r & 0x8000 != 0 => (r & 0x7FFF) as f32 / 1024.0,
                    r => r as f32,
                };
                let configured = word(0x20);
                out.sticks.push(Stick {
                    slot: text(0x10),
                    size_gb: mb / 1024.0,
                    kind: match byte(0x12) {
                        0x18 => "DDR3",
                        0x1A => "DDR4",
                        0x1E => "LPDDR4",
                        0x22 => "DDR5",
                        0x23 => "LPDDR5",
                        _ => "Memory",
                    },
                    speed: if configured != 0 { configured } else { word(0x15) },
                    part: text(0x1A),
                });
            }
            _ => {}
        }
        t = rest.get(end + 2..).unwrap_or(&[]);
    }
    out
}

/// "Micro-Star International Co., Ltd." is better known as MSI.
fn maker(name: &str) -> &str {
    match name.split_whitespace().next().unwrap_or("") {
        "Micro-Star" => "MSI",
        "ASUSTeK" => "ASUS",
        first => first,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn parses_board_and_survives_truncation() {
        let mut t = vec![2, 8, 0, 0, 1, 2, 0, 0];
        t.extend(b"MSI\0B550\0\0");
        assert_eq!(super::parse(&t).board, "MSI B550");
        for n in 0..t.len() {
            super::parse(&t[..n]);
        }
    }
}
