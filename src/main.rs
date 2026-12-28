#![windows_subsystem = "windows"]

mod cputemp;
mod drives;
mod external;
mod fps;
mod gpu;
mod instance;
mod pdh;
mod sensors;
mod smbios;
mod ui;
mod update;

use std::sync::{Arc, Mutex};

pub type Shared = Arc<Mutex<sensors::Snapshot>>;

fn main() -> eframe::Result {
    let args: Vec<String> = std::env::args().collect();

    // `pc-monitor --dump file.txt` writes one set of readings to a file and quits.
    if args.get(1).map(String::as_str) == Some("--dump") {
        let mut c = sensors::Collector::new();
        for _ in 0..6 {
            std::thread::sleep(std::time::Duration::from_secs(1));
            c.sample();
        }
        let path = args.get(2).cloned().unwrap_or_else(|| "pc-monitor.txt".into());
        if let Err(e) = std::fs::write(&path, format!("{}{:#?}", fps::report(), c.snap)) {
            eprintln!("could not write {path}: {e}");
        }
        fps::stop();
        return Ok(());
    }

    let config = ui::Config::load();
    let relaunched = args.iter().any(|a| a == "--elevated");
    let Some(_only) = instance::claim(if relaunched { 8000 } else { 0 }) else {
        instance::show_running_copy();
        return Ok(());
    };
    // If the user says no, carry on without FPS.
    if config.ask_admin && !relaunched && !ui::is_admin() && ui::relaunch_as_admin() {
        return Ok(());
    }

    update::remove_old_version();

    // Keeps the readings updating while a game or render is using the whole processor.
    unsafe {
        use windows::Win32::System::Threading::*;
        let _ = SetPriorityClass(GetCurrentProcess(), ABOVE_NORMAL_PRIORITY_CLASS);
    }
    let (shared, window) = ui::start_reading();
    let result = eframe::run_native(
        "PC Monitor",
        eframe::NativeOptions { viewport: ui::viewport(&config), ..Default::default() },
        Box::new(move |cc| Ok(Box::new(ui::Monitor::new(cc, config, shared, window)))),
    );
    fps::stop();
    result
}
