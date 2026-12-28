//! Keeps to one running copy on the PC: a second one would take over the first one's FPS counter,
//! which Windows shares between everyone signed in.
use windows::Win32::{Foundation::*, System::Threading::*, UI::WindowsAndMessaging::*};
use windows::core::w;

/// Held for as long as the app runs; Windows releases it when the app ends.
pub struct Only(#[allow(dead_code)] HANDLE);

/// `wait_ms` gives a copy that is restarting as administrator time to close.
pub fn claim(wait_ms: u32) -> Option<Only> {
    unsafe {
        // An error here means a copy running as administrator owns it.
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(wait_ms as u64);
        loop {
            if let Ok(m) = CreateMutexW(None, false, w!(r"Global\PcMonitorRunning")) {
                let left = deadline.saturating_duration_since(std::time::Instant::now()).as_millis() as u32;
                let r = WaitForSingleObject(m, left);
                if r == WAIT_OBJECT_0 || r == WAIT_ABANDONED {
                    return Some(Only(m));
                }
                let _ = CloseHandle(m);
            }
            if std::time::Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }
}

pub fn show_running_copy() {
    unsafe {
        if let Ok(h) = FindWindowW(None, w!("PC Monitor")) {
            let _ = ShowWindow(h, SW_RESTORE);
            let _ = SetForegroundWindow(h);
        }
    }
}
