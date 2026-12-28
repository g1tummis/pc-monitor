//! Counts the frames each program shows, using Windows' own graphics events (ETW).
//! Nothing is injected into the game. Windows only allows this for administrators.
use std::collections::{HashMap, VecDeque};
use std::sync::{
    LazyLock, Mutex,
    atomic::{AtomicBool, Ordering},
};
use windows::Win32::{Foundation::*, System::Diagnostics::Etw::*, System::SystemInformation::GetSystemTimeAsFileTime};
use windows::core::{GUID, PWSTR, w};

const SESSION: windows::core::PCWSTR = w!("PcMonitorFrames");
const DXGI: GUID = GUID::from_u128(0xca11c036_0102_4a2d_a6ad_f03cfed5d3c9);
const DXGKRNL: GUID = GUID::from_u128(0x802ec45a_1e99_4b83_9920_87c98277ba9d);
const KERNEL_PRESENT_KEYWORD: u64 = 0x800_0000;
/// Timestamps are in units of 100 ns.
const SECOND: i64 = 10_000_000;

#[derive(PartialEq, Eq, Hash, Clone, Copy)]
struct Stream {
    pid: u32,
    /// DXGI (DirectX 10-12) is counted per swap chain; anything else (Vulkan, OpenGL, DirectX 9) by the kernel.
    dxgi: bool,
    chain: u64,
}

static FRAMES: LazyLock<Mutex<HashMap<Stream, VecDeque<i64>>>> = LazyLock::new(Default::default);
static RUNNING: AtomicBool = AtomicBool::new(false);

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rate {
    pub fps: f32,
    pub frame_ms: f32,
    /// Frame rate during the slowest 1% of the last 10 seconds.
    pub low: Option<f32>,
}

pub fn running() -> bool {
    RUNNING.load(Ordering::Relaxed)
}

#[repr(C)]
struct Properties {
    p: EVENT_TRACE_PROPERTIES,
    name: [u16; 64],
}

fn properties() -> Properties {
    let mut x: Properties = unsafe { std::mem::zeroed() };
    x.p.Wnode.BufferSize = size_of::<Properties>() as u32;
    x.p.Wnode.Flags = WNODE_FLAG_TRACED_GUID;
    x.p.Wnode.ClientContext = 1; // high-resolution clock
    x.p.BufferSize = 64;
    x.p.LogFileMode = EVENT_TRACE_REAL_TIME_MODE;
    x.p.FlushTimer = 1;
    x.p.LoggerNameOffset = std::mem::offset_of!(Properties, name) as u32;
    x
}

/// Stops the event session. It would otherwise outlive this program.
pub fn stop() {
    let mut x = properties();
    unsafe {
        let _ = ControlTraceW(Default::default(), SESSION, &mut x.p, EVENT_TRACE_CONTROL_STOP);
    }
    RUNNING.store(false, Ordering::Relaxed);
}

fn start_session() -> Option<CONTROLTRACE_HANDLE> {
    stop(); // clear a session left over from a crash
    let mut handle = CONTROLTRACE_HANDLE::default();
    let mut x = properties();
    let r = unsafe { StartTraceW(&mut handle, SESSION, &mut x.p) };
    (r == ERROR_SUCCESS).then_some(handle)
}

fn enable(session: CONTROLTRACE_HANDLE, provider: &GUID, keyword: u64, ids: &[u16]) -> bool {
    // EVENT_FILTER_EVENT_ID: { include: u8, reserved: u8, count: u16, ids: [u16] }
    let mut filter = vec![1u16, ids.len() as u16];
    filter.extend(ids);
    let mut desc = EVENT_FILTER_DESCRIPTOR {
        Ptr: filter.as_ptr() as u64,
        Size: (filter.len() * 2) as u32,
        Type: EVENT_FILTER_TYPE_EVENT_ID,
    };
    let params = ENABLE_TRACE_PARAMETERS {
        Version: ENABLE_TRACE_PARAMETERS_VERSION_2,
        EnableFilterDesc: &mut desc,
        FilterDescCount: 1,
        ..Default::default()
    };
    let r = unsafe {
        EnableTraceEx2(
            session,
            provider,
            EVENT_CONTROL_CODE_ENABLE_PROVIDER.0,
            TRACE_LEVEL_INFORMATION as u8,
            keyword,
            0,
            0,
            Some(&params),
        )
    };
    r == ERROR_SUCCESS
}

pub fn start() {
    let Some(session) = start_session() else { return };
    let dxgi = enable(session, &DXGI, 0, &[42, 55]);
    let kernel = enable(session, &DXGKRNL, KERNEL_PRESENT_KEYWORD, &[184]);
    if !dxgi && !kernel {
        stop();
        return;
    }
    RUNNING.store(true, Ordering::Relaxed);
    std::thread::spawn(|| unsafe {
        let mut name: Vec<u16> = SESSION.as_wide().iter().copied().chain([0]).collect();
        let mut log = EVENT_TRACE_LOGFILEW { LoggerName: PWSTR(name.as_mut_ptr()), ..Default::default() };
        log.Anonymous1.ProcessTraceMode = PROCESS_TRACE_MODE_REAL_TIME | PROCESS_TRACE_MODE_EVENT_RECORD;
        log.Anonymous2.EventRecordCallback = Some(on_event);
        let trace = OpenTraceW(&mut log);
        if trace.Value != u64::MAX {
            let _ = ProcessTrace(&[trace], None, None); // returns when the session stops
            let _ = CloseTrace(trace);
        }
        RUNNING.store(false, Ordering::Relaxed);
    });
}

unsafe extern "system" fn on_event(record: *mut EVENT_RECORD) {
    let r = unsafe { &*record };
    let h = &r.EventHeader;
    let stream = if h.ProviderId == DXGI && matches!(h.EventDescriptor.Id, 42 | 55) {
        // Payload: swap chain pointer, then flags. Flag 1 is a test call that shows nothing.
        let ptr = if h.Flags as u32 & EVENT_HEADER_FLAG_32_BIT_HEADER != 0 { 4 } else { 8 };
        if (r.UserDataLength as usize) < ptr + 4 {
            return;
        }
        let data = unsafe { std::slice::from_raw_parts(r.UserData as *const u8, ptr + 4) };
        if data[ptr] & 1 != 0 {
            return;
        }
        let chain = data[..ptr].iter().rev().fold(0u64, |a, b| a << 8 | *b as u64);
        Stream { pid: h.ProcessId, dxgi: true, chain }
    } else if h.ProviderId == DXGKRNL && h.EventDescriptor.Id == 184 {
        Stream { pid: h.ProcessId, dxgi: false, chain: 0 }
    } else {
        return;
    };
    if let Ok(mut f) = FRAMES.lock() {
        let q = f.entry(stream).or_default();
        q.push_back(h.TimeStamp);
        while q.front().is_some_and(|t| h.TimeStamp - t > 10 * SECOND) {
            q.pop_front();
        }
    }
}

/// Current frame rate of a program, from its busiest stream.
pub fn rate(pid: u32) -> Option<Rate> {
    let now = unsafe { GetSystemTimeAsFileTime() };
    let now = (now.dwHighDateTime as i64) << 32 | now.dwLowDateTime as i64;
    let mut f = FRAMES.lock().ok()?;
    f.retain(|_, q| q.back().is_some_and(|t| now - t < 3 * SECOND));
    let best = |dxgi: bool| {
        f.iter()
            .filter(|(s, _)| s.pid == pid && s.dxgi == dxgi)
            .filter_map(|(_, q)| measure(q.iter().copied()))
            .max_by(|a, b| a.fps.total_cmp(&b.fps))
    };
    best(true).or_else(|| best(false))
}

/// Everything being counted, for the `--dump` report.
pub fn report() -> String {
    let Ok(f) = FRAMES.lock() else { return String::new() };
    let mut out = format!("Frame counter running: {}\n", running());
    for (s, q) in f.iter() {
        let kind = if s.dxgi { "DXGI" } else { "kernel" };
        out += &format!("process {} {kind}: {} frames, {:?}\n", s.pid, q.len(), measure(q.iter().copied()));
    }
    out
}

fn measure(times: impl Iterator<Item = i64>) -> Option<Rate> {
    // Events from different CPU cores can arrive slightly out of order.
    let mut t: Vec<i64> = times.collect();
    t.sort_unstable();
    let last = *t.last()?;
    // Start one frame before the last second, so a burst after a pause isn't mistaken for a high frame rate.
    let recent = &t[t.partition_point(|x| *x < last - SECOND).saturating_sub(1)..];
    if recent.len() < 2 || last == recent[0] {
        return None;
    }
    let fps = (recent.len() - 1) as f32 * SECOND as f32 / (last - recent[0]) as f32;
    let mut gaps: Vec<i64> = t.windows(2).map(|w| w[1] - w[0]).collect();
    gaps.sort_unstable();
    let slow = gaps[(gaps.len() * 99 / 100).min(gaps.len() - 1)];
    Some(Rate {
        fps,
        frame_ms: 1000.0 / fps,
        low: (gaps.len() >= 100 && slow > 0).then(|| SECOND as f32 / slow as f32),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steady_60_fps() {
        let r = measure((0..600).map(|i| i * SECOND / 60)).unwrap();
        assert!((r.fps - 60.0).abs() < 0.1 && (r.low.unwrap() - 60.0).abs() < 0.1);
    }

    #[test]
    fn stutter_shows_in_low_only() {
        let mut t = 0;
        let times: Vec<i64> = (0..1000)
            .map(|i| {
                t += if i % 50 == 0 { SECOND / 20 } else { SECOND / 100 };
                t
            })
            .collect();
        let r = measure(times.into_iter()).unwrap();
        assert!(r.fps > 80.0);
        assert!((r.low.unwrap() - 20.0).abs() < 0.5);
    }

    #[test]
    fn short_bursts_are_not_a_high_frame_rate() {
        // Two frames 10 ms apart, once every two seconds.
        let times = (0..5).flat_map(|i| [i * 2 * SECOND, i * 2 * SECOND + SECOND / 100]);
        assert!(measure(times).unwrap().fps < 2.0);
    }

    #[test]
    fn too_few_frames() {
        assert_eq!(measure([5].into_iter()), None);
    }
}
