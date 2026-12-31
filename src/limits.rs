//! Local CPU topology and admission checks. The scheduler polls these checks;
//! collecting swap activity must never sleep on a runtime worker.
use anyhow::Result;
use std::{
    sync::Mutex,
    time::{Duration, Instant},
};

pub fn threads() -> usize {
    // Honors the process affinity mask and CPU quotas on Linux.
    std::thread::available_parallelism().map_or(1, usize::from)
}

pub fn cores() -> Result<usize> {
    platform::topology().map(|(cores, _)| cores)
}

pub fn sockets() -> Result<usize> {
    platform::topology().map(|(_, sockets)| sockets)
}

pub fn available_memory() -> Result<u64> {
    platform::memory()
}

pub fn can_start(max_load: Option<f64>, memfree: Option<u64>, noswap: bool) -> Result<bool> {
    if let Some(load) = max_load {
        anyhow::ensure!(load.is_finite(), "Invalid --load");
        if platform::load()? >= load.max(0.01) {
            return Ok(false);
        }
    }
    if let Some(bytes) = memfree
        && available_memory()? < bytes
    {
        return Ok(false);
    }
    if noswap {
        static SWAP: Mutex<Swap> = Mutex::new(Swap::New);
        let mut sample = SWAP.lock().unwrap_or_else(|e| e.into_inner());
        return sample.ready(Instant::now(), platform::swap);
    }
    Ok(true)
}

enum Swap {
    New,
    Sampling(Instant, (u64, u64), bool),
    Cached(Instant, bool),
}

impl Swap {
    fn ready(
        &mut self,
        now: Instant,
        counters: impl FnOnce() -> Result<(u64, u64)>,
    ) -> Result<bool> {
        // As in GNU Parallel, measure over one second, refresh every ten,
        // and block launches only if *both* swap counters increased.
        match *self {
            Swap::Sampling(at, _, old) if now.duration_since(at) < Duration::from_secs(1) => {
                Ok(old)
            }
            Swap::Sampling(at, (a, b), _) => {
                let (x, y) = counters()?;
                let ready = x <= a || y <= b;
                *self = Swap::Cached(at, ready);
                Ok(ready)
            }
            Swap::Cached(at, old) if now.duration_since(at) < Duration::from_secs(10) => Ok(old),
            _ => {
                let old = matches!(*self, Swap::Cached(_, true));
                *self = Swap::Sampling(now, counters()?, old);
                Ok(old)
            }
        }
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use anyhow::{Context, Result, ensure};
    use std::{ffi::CStr, sync::OnceLock};

    fn cpu_count(name: &CStr) -> Result<usize> {
        let mut value = 0u32;
        let mut len = size_of_val(&value);
        // SAFETY: the queried hw.* keys return a 32-bit integer. Only the
        // writable buffer and its size are supplied, with no new value.
        let status = unsafe {
            libc::sysctlbyname(
                name.as_ptr(),
                (&raw mut value).cast(),
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        if status != 0 {
            return Err(std::io::Error::last_os_error())
                .with_context(|| format!("Reading {name:?}"));
        }
        ensure!(
            value > 0 && len == size_of_val(&value),
            "Invalid CPU count in {name:?}"
        );
        Ok(value as usize)
    }

    pub fn topology() -> Result<(usize, usize)> {
        Ok((cpu_count(c"hw.physicalcpu")?, cpu_count(c"hw.packages")?))
    }

    fn vm() -> Result<libc::vm_statistics64> {
        // Keep a single send right for the lifetime of the process.
        static HOST: OnceLock<libc::mach_port_t> = OnceLock::new();
        // SAFETY: vm_statistics64 consists of integer counters and accepts
        // zero initialization. The count is in units of Mach integer_t.
        unsafe {
            #[allow(
                deprecated,
                reason = "libc still exposes the supported Darwin Mach ABI"
            )]
            let host = *HOST.get_or_init(|| libc::mach_host_self());
            let mut stats: libc::vm_statistics64 = std::mem::zeroed();
            let mut count = libc::HOST_VM_INFO64_COUNT;
            let result = libc::host_statistics64(
                host,
                libc::HOST_VM_INFO64,
                (&raw mut stats).cast(),
                &mut count,
            );
            ensure!(
                result == libc::KERN_SUCCESS,
                "host_statistics64 returned {result}"
            );
            Ok(stats)
        }
    }

    pub fn memory() -> Result<u64> {
        let s = vm()?;
        // SAFETY: vm_page_size is initialized by the system at process start.
        let page_size = unsafe { libc::vm_page_size } as u64;
        Ok((u64::from(s.free_count) + u64::from(s.inactive_count)) * page_size)
    }

    pub fn swap() -> Result<(u64, u64)> {
        let stats = vm()?;
        Ok((stats.swapins, stats.swapouts))
    }

    pub fn load() -> Result<f64> {
        // Darwin exposes a smoothed average through getloadavg. GNU's --load
        // uses the instantaneous count of runnable or blocked processes.
        let states = std::process::Command::new("/bin/ps")
            .args(["-A", "-o", "state="])
            .output();
        // Sandboxed launchers may deny process enumeration while allowing
        // aggregate load statistics. Use that estimate only in this case.
        if let Err(e) = &states
            && e.kind() == std::io::ErrorKind::PermissionDenied
        {
            let mut one_minute = 0.0;
            // SAFETY: the supplied buffer holds exactly one double.
            if unsafe { libc::getloadavg(&mut one_minute, 1) } == 1 {
                return Ok(one_minute);
            }
        }
        let states = states.context("Reading process states for --load")?;
        ensure!(
            states.status.success(),
            "Cannot read process states for --load"
        );
        Ok(runnable(&states.stdout))
    }

    fn runnable(states: &[u8]) -> f64 {
        let running = states
            .split(|&c| c == b'\n')
            .filter(|line| matches!(line.trim_ascii_start().first(), Some(b'R' | b'D' | b'O')))
            .count();
        running.saturating_sub(1) as f64
    }

    #[test]
    fn instant_load_omits_ps_itself() {
        assert_eq!(runnable(b"S+\nR\n R+\nD\nU\nO\n"), 3.0);
        assert_eq!(runnable(b"S\n"), 0.0);
    }
}

#[cfg(any(target_os = "linux", test))]
mod procfs {
    use anyhow::{Context, Result};
    use std::path::Path;

    pub(super) fn value(src: &str, name: &str) -> Result<u64> {
        src.lines()
            .filter_map(|line| {
                let mut fields = line.split_ascii_whitespace();
                Some((fields.next()?, fields.next()?))
            })
            .find(|(k, _)| *k == name)
            .with_context(|| format!("Missing system counter {name}"))?
            .1
            .parse()
            .with_context(|| format!("Invalid system counter {name}"))
    }

    pub(super) fn free_bytes(meminfo: &str) -> Result<u64> {
        let mut kb = value(meminfo, "MemFree:")?;
        for key in ["Buffers:", "Cached:", "SwapCached:"] {
            kb = kb.saturating_add(value(meminfo, key).unwrap_or(0));
        }
        Ok(kb.saturating_mul(1024))
    }

    pub(super) fn load(stat: &str) -> Result<f64> {
        let running = value(stat, "procs_running")?.saturating_sub(1);
        Ok(running.saturating_add(value(stat, "procs_blocked")?) as f64)
    }

    // Linux's host-wide /proc/meminfo can overstate memory in containers.
    // File cache on the inactive list is reclaimable within the cgroup.
    pub(super) fn bounded_memory(root: &Path, path: &str, mut available: u64) -> u64 {
        let path = path.trim_start_matches('/');
        let mut dir = if path.split('/').any(|s| s == "..") {
            root.to_owned()
        } else {
            root.join(path)
        };
        loop {
            let number = |key: &str| {
                std::fs::read_to_string(dir.join(key))
                    .ok()?
                    .trim()
                    .parse::<u64>()
                    .ok()
            };
            if let (Some(limit), Some(used)) = (number("memory.max"), number("memory.current")) {
                let inactive = std::fs::read_to_string(dir.join("memory.stat"))
                    .ok()
                    .and_then(|s| value(&s, "inactive_file").ok())
                    .unwrap_or(0);
                available = available.min(limit.saturating_sub(used.saturating_sub(inactive)));
            }
            if dir == root || !dir.pop() {
                break;
            }
        }
        available
    }

    pub(super) fn allowed(mask: &str, cpu: usize) -> bool {
        mask.split(',').any(|range| {
            let (lo, hi) = range.split_once('-').unwrap_or((range, range));
            matches!((lo.parse::<usize>(),hi.parse::<usize>()), (Ok(l), Ok(h)) if l <= cpu && cpu <= h)
        })
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use super::{procfs, threads};
    use anyhow::{Context, Result};
    use std::{collections::HashSet, fs::read_to_string, path::Path};

    pub fn topology() -> Result<(usize, usize)> {
        let status = read_to_string("/proc/self/status")?;
        let mask = status
            .lines()
            .find_map(|s| s.strip_prefix("Cpus_allowed_list:"))
            .context("Cannot read CPU affinity")?
            .trim();
        let mut cores = HashSet::new();
        let mut packages = HashSet::new();
        for entry in std::fs::read_dir("/sys/devices/system/cpu")? {
            let entry = entry?;
            let Some(cpu) = entry
                .file_name()
                .to_str()
                .and_then(|s| s.strip_prefix("cpu"))
                .and_then(|s| s.parse::<usize>().ok())
            else {
                continue;
            };
            if !procfs::allowed(mask, cpu) {
                continue;
            }
            let dir = entry.path().join("topology");
            let package = read_to_string(dir.join("physical_package_id"))?
                .trim()
                .parse::<i32>()?;
            let core = read_to_string(dir.join("core_id"))?.trim().parse::<i32>()?;
            packages.insert(package);
            cores.insert((package, core));
        }
        anyhow::ensure!(!cores.is_empty(), "No CPUs available in the affinity mask");
        let limit = threads();
        Ok((cores.len().min(limit), packages.len().min(limit)))
    }

    pub fn memory() -> Result<u64> {
        let available = procfs::free_bytes(&read_to_string("/proc/meminfo")?)?;
        let groups = read_to_string("/proc/self/cgroup").unwrap_or_default();
        if let Some(dir) = groups.lines().find_map(|s| s.strip_prefix("0::")) {
            return Ok(procfs::bounded_memory(
                Path::new("/sys/fs/cgroup"),
                dir,
                available,
            ));
        }
        Ok(available)
    }

    pub fn load() -> Result<f64> {
        procfs::load(&read_to_string("/proc/stat")?)
    }

    pub fn swap() -> Result<(u64, u64)> {
        let stats = read_to_string("/proc/vmstat")?;
        Ok((
            procfs::value(&stats, "pswpin")?,
            procfs::value(&stats, "pswpout")?,
        ))
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
mod platform {
    use anyhow::{Result, bail};
    pub fn topology() -> Result<(usize, usize)> {
        bail!("Physical CPU topology is unavailable on this platform")
    }
    pub fn memory() -> Result<u64> {
        bail!("--memfree is unavailable on this platform")
    }
    pub fn swap() -> Result<(u64, u64)> {
        bail!("--noswap is unavailable on this platform")
    }
    pub fn load() -> Result<f64> {
        bail!("--load is unavailable on this platform")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unconstrained_has_no_platform_dependency() {
        assert!(threads() >= 1);
        assert!(can_start(None, None, false).unwrap());
        assert!(can_start(Some(f64::NAN), None, false).is_err());
    }

    #[test]
    fn swap_uses_deltas_in_both_directions() {
        let mut s = Swap::New;
        let start = Instant::now();
        let mut probe = |elapsed, x, y| {
            s.ready(start + Duration::from_secs(elapsed), || Ok((x, y)))
                .unwrap()
        };
        assert!(!probe(0, 10, 20));
        assert!(probe(1, 10, 21));
        assert!(probe(10, 11, 22));
        assert!(!probe(11, 12, 23));
        assert!(!probe(12, 12, 23));
        assert!(!probe(20, 12, 23));
        assert!(probe(21, 13, 23));
    }

    #[test]
    fn linux_counters_and_affinity() {
        let info = "Buffers: 4 kB\nCached: 8 kB\nSwapCached: 1 kB\nMemFree: 15 kB\n";
        assert_eq!(procfs::free_bytes(info).unwrap(), 28 * 1024);
        assert_eq!(
            procfs::load("procs_running 5\nprocs_blocked 2").unwrap(),
            6.0
        );
        assert!(procfs::allowed("1,4-7,9", 6));
        assert!(!procfs::allowed("1,4-7,9", 3));
        assert!(procfs::allowed("1,4-7,9", 9));
    }

    #[test]
    fn limit_accounts_for_reclaimable_cache_and_ancestors() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        std::fs::create_dir(dir.join("group")).unwrap();
        for (name, value) in [
            ("memory.max", "900"),
            ("memory.current", "700"),
            ("memory.stat", "inactive_file 40"),
            ("group/memory.max", "max"),
            ("group/memory.current", "650"),
        ] {
            std::fs::write(dir.join(name), value).unwrap();
        }
        assert_eq!(procfs::bounded_memory(dir, "/group", 1000), 240);
        assert_eq!(procfs::bounded_memory(dir, "/group", 100), 100);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn host_memory_probe() {
        assert!(available_memory().is_ok());
        assert!(!can_start(None, Some(u64::MAX), false).unwrap());
        assert!(platform::swap().is_ok());
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn host_cpu_probe() -> Result<()> {
        let packages = sockets()?;
        let count = cores()?;
        assert!(packages > 0 && count >= packages);
        #[cfg(target_os = "linux")]
        assert!(can_start(Some(f64::MAX), None, false)?);
        Ok(())
    }
}
