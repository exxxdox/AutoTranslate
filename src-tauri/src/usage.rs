use serde::Serialize;
use std::collections::HashSet;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};
use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE};
use windows::Win32::Globalization::GetUserDefaultUILanguage;
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Performance::{
    PDH_CSTATUS_NO_INSTANCE, PDH_CSTATUS_VALID_DATA, PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE,
    PDH_HCOUNTER, PDH_HQUERY, PDH_MORE_DATA, PDH_NO_DATA, PdhAddEnglishCounterW,
    PdhCollectQueryData, PdhGetFormattedCounterArrayW, PdhOpenQueryW,
};
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, PROCESS_ACCESS_RIGHTS, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_VM_READ,
};
use windows::core::PCWSTR;

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Usage {
    memory_mb: u64,
    vram_mb: Option<u64>,
    cpu_percent: Option<f32>,
}

pub fn uses_chinese(locale: Option<&str>) -> bool {
    match locale {
        Some(locale) => locale.starts_with("zh"),
        // The interface follows the Windows UI language when no choice is saved.
        None => system_language_is_chinese(),
    }
}

fn system_language_is_chinese() -> bool {
    // SAFETY: GetUserDefaultUILanguage has no preconditions and touches no memory we own.
    unsafe { GetUserDefaultUILanguage() & 0x3ff == 0x04 }
}

fn cpu_percent(previous: (u64, Instant), current: u64, now: Instant, cores: f64) -> f32 {
    let elapsed = now.saturating_duration_since(previous.1).as_secs_f64();
    if elapsed <= 0.0 || cores <= 0.0 {
        return 0.0;
    }
    // GetProcessTimes reports 100 ns ticks; normalize against wall time and core count.
    let used = current.saturating_sub(previous.0) as f64 / 10_000_000.0;
    (used / elapsed / cores * 100.0).clamp(0.0, 100.0) as f32
}

fn ticks(value: FILETIME) -> u64 {
    (u64::from(value.dwHighDateTime) << 32) | u64::from(value.dwLowDateTime)
}

fn with_process<T>(
    pid: u32,
    access: PROCESS_ACCESS_RIGHTS,
    read: impl FnOnce(HANDLE) -> Option<T>,
) -> Option<T> {
    // SAFETY: OpenProcess returns an owned handle that is closed after the read.
    unsafe {
        let handle = OpenProcess(access, false, pid).ok()?;
        let result = read(handle);
        let _ = CloseHandle(handle);
        result
    }
}

fn cpu_ticks(tree: &HashSet<u32>) -> Option<u64> {
    let mut total = 0;
    let mut measured = false;
    for &pid in tree {
        let ticks = with_process(pid, PROCESS_QUERY_LIMITED_INFORMATION, |handle| {
            let mut creation = FILETIME::default();
            let mut exit = FILETIME::default();
            let mut kernel = FILETIME::default();
            let mut user = FILETIME::default();
            // SAFETY: every out-pointer is a valid FILETIME owned by this frame.
            unsafe { GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user) }
                .is_ok()
                .then(|| ticks(kernel) + ticks(user))
        });
        if let Some(ticks) = ticks {
            total += ticks;
            measured = true;
        }
    }
    measured.then_some(total)
}

fn memory_mb(tree: &HashSet<u32>) -> u64 {
    let bytes: u64 = tree
        .iter()
        .filter_map(|&pid| {
            with_process(
                pid,
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ,
                |handle| {
                    let mut counters = PROCESS_MEMORY_COUNTERS {
                        cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
                        ..Default::default()
                    };
                    // SAFETY: the counter size matches the struct and the handle stays open.
                    unsafe { GetProcessMemoryInfo(handle, &mut counters, counters.cb) }
                        .is_ok()
                        .then_some(counters.WorkingSetSize as u64)
                },
            )
        })
        .sum();
    bytes / (1024 * 1024)
}

fn pid_from_instance(name: &str) -> Option<u32> {
    name.strip_prefix("pid_")?.split('_').next()?.parse().ok()
}

fn process_tree(root: u32) -> HashSet<u32> {
    let mut edges = Vec::new();
    // SAFETY: the snapshot is closed before returning and the entry buffer is initialized.
    unsafe {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return HashSet::from([root]);
        };
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        if Process32FirstW(snapshot, &mut entry).is_ok() {
            loop {
                edges.push((entry.th32ProcessID, entry.th32ParentProcessID));
                if Process32NextW(snapshot, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snapshot);
    }
    let mut tree = HashSet::from([root]);
    // Repeatedly add children so the sidecar's own children (the ASR server) are included.
    loop {
        let before = tree.len();
        for &(pid, parent) in &edges {
            if tree.contains(&parent) {
                tree.insert(pid);
            }
        }
        if tree.len() == before {
            return tree;
        }
    }
}

struct Sampler {
    query: Option<PDH_HQUERY>,
    counter: Option<PDH_HCOUNTER>,
    previous_cpu: Option<(u64, Instant)>,
    cores: f64,
}

impl Sampler {
    fn new() -> Self {
        let mut query = PDH_HQUERY::default();
        let mut counter = PDH_HCOUNTER::default();
        // SAFETY: both handles are initialized by PDH; the counter path outlives the call.
        let ready = unsafe {
            if PdhOpenQueryW(PCWSTR::null(), 0, &mut query) != 0 {
                false
            } else {
                // Every process is collected once; vram_mb keeps only this app's process tree.
                let path = windows::core::w!(r"\GPU Process Memory(*)\Local Usage");
                PdhAddEnglishCounterW(query, path, 0, &mut counter) == 0
            }
        };
        Self {
            query: ready.then_some(query),
            counter: ready.then_some(counter),
            previous_cpu: None,
            cores: std::thread::available_parallelism().map_or(1, |cores| cores.get()) as f64,
        }
    }

    fn vram_mb(&self, tree: &HashSet<u32>) -> Option<u64> {
        let (query, counter) = (self.query?, self.counter?);
        // SAFETY: handles were created by PDH; the returned array is read only inside its buffer.
        unsafe {
            if PdhCollectQueryData(query) != 0 {
                return None;
            }
            let mut bytes = 0u32;
            let mut count = 0u32;
            let status =
                PdhGetFormattedCounterArrayW(counter, PDH_FMT_DOUBLE, &mut bytes, &mut count, None);
            if status == PDH_CSTATUS_NO_INSTANCE || status == PDH_NO_DATA {
                return Some(0);
            }
            if status != PDH_MORE_DATA {
                return None;
            }
            // u64 elements keep the buffer aligned for PDH_FMT_COUNTERVALUE_ITEM_W.
            let mut buffer = vec![0u64; (bytes as usize).div_ceil(8)];
            let status = PdhGetFormattedCounterArrayW(
                counter,
                PDH_FMT_DOUBLE,
                &mut bytes,
                &mut count,
                Some(buffer.as_mut_ptr().cast()),
            );
            if status != 0 {
                return None;
            }
            let items = std::slice::from_raw_parts(
                buffer.as_ptr().cast::<PDH_FMT_COUNTERVALUE_ITEM_W>(),
                count as usize,
            );
            let total: f64 = items
                .iter()
                .filter_map(|item| {
                    if item.FmtValue.CStatus != PDH_CSTATUS_VALID_DATA {
                        return None;
                    }
                    let pid = pid_from_instance(&item.szName.to_string().ok()?)?;
                    tree.contains(&pid)
                        .then_some(item.FmtValue.Anonymous.doubleValue)
                })
                .sum();
            Some((total / (1024.0 * 1024.0)).round() as u64)
        }
    }

    fn sample(&mut self) -> Usage {
        let tree = process_tree(std::process::id());
        let now = Instant::now();
        let cpu_percent = match cpu_ticks(&tree) {
            Some(current) => self
                .previous_cpu
                .replace((current, now))
                .map(|previous| cpu_percent(previous, current, now, self.cores)),
            None => None,
        };
        Usage {
            memory_mb: memory_mb(&tree),
            vram_mb: self.vram_mb(&tree),
            cpu_percent,
        }
    }
}

pub fn spawn(app: AppHandle) {
    std::thread::spawn(move || {
        let mut sampler = Sampler::new();
        loop {
            std::thread::sleep(Duration::from_secs(1));
            let _ = app.emit_to("settings", "usage", &sampler.sample());
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_usage_is_normalized_by_elapsed_time_and_core_count() {
        let start = Instant::now();
        let now = start + Duration::from_secs(1);
        // One second of CPU time over one second on four cores is a quarter of the machine.
        assert_eq!(cpu_percent((0, start), 10_000_000, now, 4.0), 25.0);
        assert_eq!(cpu_percent((5, start), 5, now, 4.0), 0.0);
    }

    #[test]
    fn process_tree_starts_with_the_current_process() {
        let tree = process_tree(std::process::id());
        assert!(tree.contains(&std::process::id()));
    }

    #[test]
    fn gpu_instance_names_map_back_to_process_ids() {
        assert_eq!(
            pid_from_instance("pid_1234_luid_0x00000000_0x0000A5C4_phys_0"),
            Some(1234)
        );
        assert_eq!(pid_from_instance("pid_12"), Some(12));
        assert_eq!(pid_from_instance("nonlocal_usage"), None);
        assert_eq!(pid_from_instance("pid_bad_x"), None);
    }

    #[test]
    fn tray_language_follows_a_saved_locale_and_falls_back_to_windows() {
        assert!(uses_chinese(Some("zh-CN")));
        assert!(uses_chinese(Some("zh")));
        assert!(!uses_chinese(Some("en")));
    }
}
