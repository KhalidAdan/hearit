//! Every direct Win32 call hearit makes, in one place: one hearit per
//! machine, an engine that can't outlive it, and starting the updater's
//! installer.

use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command};
use std::ptr::null;
use std::sync::OnceLock;
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows_sys::Win32::System::Threading::{
    CreateMutexW, OpenProcess, QueryFullProcessImageNameW, TerminateProcess, CREATE_NEW_CONSOLE,
    CREATE_NO_WINDOW, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
};
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOW;

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// One hearit per machine. Two instances means two engines fighting over
/// one hotkey, one port, and — the expensive part — double the VRAM. A
/// named mutex is the classic Windows answer; the handle is deliberately
/// leaked so the claim lasts exactly as long as the process.
pub fn already_running() -> bool {
    let name = wide("Local\\hearit-single-instance");
    unsafe {
        let handle = CreateMutexW(null(), 0, name.as_ptr());
        !handle.is_null() && GetLastError() == ERROR_ALREADY_EXISTS
    }
}

/// For a console program that should run unseen.
pub fn hide_console(command: &mut Command) -> &mut Command {
    command.creation_flags(CREATE_NO_WINDOW)
}

/// For a console program the user should watch.
pub fn own_console(command: &mut Command) -> &mut Command {
    command.creation_flags(CREATE_NEW_CONSOLE)
}

/// The job object every spawned engine is assigned to. Its one limit is
/// KILL_ON_JOB_CLOSE: when hearit dies — cleanly, by crash, by Task
/// Manager, by a dev run torn down mid-flight — the OS closes our handle,
/// the job closes, and the engine dies with us. Without it an orphaned
/// engine squats on gigabytes until someone notices (2026-08-02: idle
/// sidecars starved a nightly Ollama run on this machine). The handle is
/// created once and deliberately never closed — it must live exactly as
/// long as the process.
fn job() -> Result<HANDLE, &'static str> {
    static JOB: OnceLock<isize> = OnceLock::new();
    let job = *JOB.get_or_init(|| unsafe {
        let job = CreateJobObjectW(null(), null());
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let limited = SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            (&raw const info).cast(),
            size_of_val(&info) as u32,
        );
        if limited == 0 {
            0
        } else {
            job as isize
        }
    });
    match job {
        0 => Err("couldn't create the job object"),
        job => Ok(job as HANDLE),
    }
}

/// Tie the engine's lifetime to ours BEFORE it can outlive a crash.
pub fn dies_with_us(child: &Child) -> Result<(), &'static str> {
    match unsafe { AssignProcessToJobObject(job()?, child.as_raw_handle()) } {
        0 => Err("couldn't assign the engine to the job object"),
        _ => Ok(()),
    }
}

/// Kill every process running exactly `program`, and say which. For engines
/// left behind by a hearit that died without cleaning up: without this, the
/// orphan keeps its VRAM AND its port, and a stale sidecar can keep
/// answering alongside a fresh one, so "the spawn worked" proves nothing
/// about being alone.
///
/// Only that exact path is touched. A python.exe of anybody else's is not
/// ours to kill.
pub fn reap(program: &Path) -> Vec<u32> {
    // Compare canonicalized, lowercased paths: the snapshot reports plain
    // "C:\..." while our resolver may hold a relative or \\?\ form.
    let canonical = |path: &Path| {
        std::fs::canonicalize(path)
            .ok()
            .map(|path| path.to_string_lossy().to_lowercase())
    };
    let Some(ours) = canonical(program) else {
        return Vec::new();
    };
    let mut reaped = Vec::new();
    for pid in pids() {
        unsafe {
            let access = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE;
            let process = OpenProcess(access, 0, pid);
            if process.is_null() {
                continue;
            }
            let mut path = [0u16; 1024];
            let mut length = path.len() as u32;
            let known = QueryFullProcessImageNameW(process, 0, path.as_mut_ptr(), &mut length) != 0;
            let theirs = String::from_utf16_lossy(&path[..length as usize]);
            if known && canonical(Path::new(&theirs)).as_ref() == Some(&ours) {
                TerminateProcess(process, 1);
                reaped.push(pid);
            }
            CloseHandle(process);
        }
    }
    reaped
}

/// Every running process.
fn pids() -> Vec<u32> {
    let mut pids = Vec::new();
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return pids;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = size_of_val(&entry) as u32;
        let mut more = Process32FirstW(snapshot, &mut entry) != 0;
        while more {
            pids.push(entry.th32ProcessID);
            more = Process32NextW(snapshot, &mut entry) != 0;
        }
        CloseHandle(snapshot);
    }
    pids
}

/// Open a program the way Explorer does, which lets Windows ask for
/// elevation when an installer needs it.
pub fn open(program: &Path, arguments: &str) -> Result<(), String> {
    let (verb, file, arguments) = (
        wide("open"),
        wide(&program.to_string_lossy()),
        wide(arguments),
    );
    let answer = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            file.as_ptr(),
            arguments.as_ptr(),
            null(),
            SW_SHOW,
        )
    };
    // Per the Win32 docs: anything above 32 means it started.
    match answer as usize {
        0..=32 => Err(format!(
            "{} didn't start (code {})",
            program.display(),
            answer as usize
        )),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Stdio;

    /// A program of our own, running for ~29s: a copy of ping, so killing
    /// every process at its path can only ever hit this one.
    fn own_program(name: &str) -> (std::path::PathBuf, Child) {
        let windows = std::env::var("SYSTEMROOT").unwrap();
        let copy = std::env::temp_dir().join(name);
        std::fs::copy(Path::new(&windows).join(r"System32\ping.exe"), &copy).unwrap();
        let child = Command::new(&copy)
            .args(["-n", "30", "127.0.0.1"])
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        (copy, child)
    }

    #[test]
    fn reaps_exactly_the_program_it_was_given() {
        let (orphan_path, mut orphan) = own_program("hearit-test-orphan.exe");
        let (_, mut stranger) = own_program("hearit-test-stranger.exe");
        assert_eq!(reap(&orphan_path), [orphan.id()]);
        assert_eq!(orphan.wait().unwrap().code(), Some(1));
        assert!(stranger.try_wait().unwrap().is_none());
        stranger.kill().unwrap();
        let _ = stranger.wait();
    }

    #[test]
    fn an_engine_can_be_tied_to_us() {
        let (_, mut child) = own_program("hearit-test-tied.exe");
        assert_eq!(dies_with_us(&child), Ok(()));
        child.kill().unwrap();
        let _ = child.wait();
    }
}
