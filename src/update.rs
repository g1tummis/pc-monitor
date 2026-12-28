//! Looks for a newer release on GitHub and, when the user presses Update, installs it.
//! Uses the curl and tar that come with Windows, so the app needs no networking code of its own.
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use windows::Win32::{Security::Cryptography::*, System::Threading::CREATE_NO_WINDOW};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const PAGE: &str = "https://github.com/g1tummis/pc-monitor/releases/latest";
const LATEST: &str = "https://api.github.com/repos/g1tummis/pc-monitor/releases/latest";
const DOWNLOADS: &str = "https://github.com/g1tummis/pc-monitor/releases/download/";
const EXE: &str = "PC Monitor.exe";

#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    pub version: String,
    url: String,
    sha256: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    /// Not checked yet
    Unknown,
    Checking,
    Latest,
    CheckFailed,
    Available(Release),
    Installing,
    InstallFailed,
    /// The new version is in place; restart to use it
    Ready,
}

static STATUS: Mutex<Status> = Mutex::new(Status::Unknown);

pub fn status() -> Status {
    STATUS.lock().unwrap().clone()
}

fn set(s: Status) {
    *STATUS.lock().unwrap() = s;
}

/// `done` is called when there is something new to show.
pub fn check(done: impl FnOnce() + Send + 'static) {
    if matches!(status(), Status::Checking | Status::Installing | Status::Ready) {
        return;
    }
    set(Status::Checking);
    std::thread::spawn(move || {
        let found = curl(&[LATEST]).and_then(|b| parse(&b));
        set(match found {
            Some(r) if newer(&r.version, VERSION) => Status::Available(r),
            Some(_) => Status::Latest,
            None => Status::CheckFailed,
        });
        done();
    });
}

pub fn install(release: Release, done: impl FnOnce() + Send + 'static) {
    set(Status::Installing);
    std::thread::spawn(move || {
        set(if try_install(&release).is_some() { Status::Ready } else { Status::InstallFailed });
        done();
    });
}

/// Starts the new version, which waits for this one to close.
pub fn restart() -> bool {
    std::env::current_exe().is_ok_and(|p| Command::new(p).arg("--elevated").spawn().is_ok())
}

/// The previous version is kept until the new one has started.
pub fn remove_old_version() {
    if let Some(old) = std::env::current_exe().ok().map(|p| old_name(&p))
        && old.exists()
    {
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(5));
            let _ = std::fs::remove_file(old);
        });
    }
}

fn old_name(exe: &Path) -> PathBuf {
    exe.with_extension("old")
}

fn try_install(r: &Release) -> Option<()> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?.join("PC Monitor update");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir(&dir).ok()?;
    let done = unpack(r, &dir).and_then(|new| swap(&exe, &new));
    let _ = std::fs::remove_dir_all(&dir);
    done
}

fn unpack(r: &Release, dir: &Path) -> Option<PathBuf> {
    let zip = curl(&[&r.url])?;
    if sha256(&zip) != r.sha256 {
        return None;
    }
    std::fs::write(dir.join("update.zip"), &zip).ok()?;
    let ok = system("tar.exe").args(["-xf", "update.zip", EXE]).current_dir(dir).status().ok()?.success();
    let new = dir.join(EXE);
    (ok && std::fs::read(&new).ok()?.starts_with(b"MZ")).then_some(new)
}

/// Windows lets a running program be renamed, but not replaced.
fn swap(exe: &Path, new: &Path) -> Option<()> {
    let old = old_name(exe);
    let _ = std::fs::remove_file(&old);
    std::fs::rename(exe, &old).ok()?;
    if std::fs::rename(new, exe).is_err() {
        let _ = std::fs::rename(&old, exe);
        return None;
    }
    Some(())
}

fn system(tool: &str) -> Command {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    let mut c = Command::new(Path::new(&root).join("System32").join(tool));
    c.creation_flags(CREATE_NO_WINDOW.0);
    c
}

fn curl(url: &[&str]) -> Option<Vec<u8>> {
    let out = system("curl.exe")
        .args(["-q", "-sfL", "--proto", "=https", "--proto-redir", "=https", "--max-time", "120", "-A", "pc-monitor"])
        .args(url)
        .output()
        .ok()?;
    out.status.success().then_some(out.stdout)
}

fn parse(json: &[u8]) -> Option<Release> {
    let v: serde_json::Value = serde_json::from_slice(json).ok()?;
    let version = v["tag_name"].as_str()?.trim_start_matches('v').to_string();
    let zip = v["assets"].as_array()?.iter().find(|a| a["name"].as_str().is_some_and(|n| n.ends_with(".zip")))?;
    let url = zip["browser_download_url"].as_str()?;
    let sha256 = zip["digest"].as_str()?.strip_prefix("sha256:")?;
    url.starts_with(DOWNLOADS).then(|| Release { version, url: url.into(), sha256: sha256.to_lowercase() })
}

fn newer(a: &str, b: &str) -> bool {
    let parts = |v: &str| v.split('.').map(|p| p.parse::<u32>().ok()).collect::<Option<Vec<_>>>();
    matches!((parts(a), parts(b)), (Some(a), Some(b)) if a > b)
}

fn sha256(data: &[u8]) -> String {
    let mut out = [0u8; 32];
    if unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, data, &mut out) }.is_err() {
        return String::new();
    }
    out.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_versions_by_number() {
        assert!(newer("0.1.10", "0.1.9"));
        assert!(newer("1.0.0", "0.9.9"));
        assert!(!newer("0.1.1", "0.1.1"));
        assert!(!newer("0.1.0", "0.1.1"));
        assert!(!newer("2.0.0-beta", "0.1.1"));
    }

    #[test]
    fn hashes() {
        assert_eq!(sha256(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }

    #[test]
    fn only_accepts_our_own_downloads() {
        let json = |url: &str| {
            format!(
                r#"{{"tag_name":"v9.0.0","assets":[{{"name":"a.zip","digest":"sha256:AB","browser_download_url":"{url}"}}]}}"#
            )
        };
        let ours = parse(json(&format!("{DOWNLOADS}v9.0.0/a.zip")).as_bytes()).unwrap();
        assert_eq!((ours.version.as_str(), ours.sha256.as_str()), ("9.0.0", "ab"));
        assert_eq!(parse(json("https://example.com/a.zip").as_bytes()), None);
    }
}
