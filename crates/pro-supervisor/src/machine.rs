//! What the operating system says about the server and about each site.
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use sysinfo::{Networks, Pid, ProcessRefreshKind, ProcessesToUpdate, System};

use crate::Running;

/// One look at the server.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct Look {
    /// Percent of all processors together.
    pub cpu: f64,
    pub cores: usize,
    pub load: f64,
    pub memory_used: u64,
    pub memory_total: u64,
    /// The disk the sites are on. `used` is everything that is not free to
    /// use, so what is left is `total - used`.
    pub disk_used: u64,
    pub disk_total: u64,
    /// Bytes since the last look.
    pub net_in: u64,
    pub net_out: u64,
    /// This program itself.
    pub own_memory: u64,
}

/// One site's process.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct Process {
    pub tenant_id: String,
    /// Processor time since the last look.
    pub cpu_ms: u64,
    pub memory: u64,
    /// Open files, where the system tells (Linux).
    pub files: u64,
}

pub struct Machine {
    system: System,
    networks: Networks,
    data_dir: PathBuf,
    /// Processor time already counted, by process.
    counted: HashMap<u32, u64>,
    looked: bool,
}

impl Machine {
    pub fn new(data_dir: &Path) -> Self {
        Self {
            system: System::new(),
            networks: Networks::new_with_refreshed_list(),
            data_dir: data_dir.to_path_buf(),
            counted: HashMap::new(),
            looked: false,
        }
    }

    /// Look now. Processor use is measured between two looks, so the first one
    /// says nothing and answers `None`.
    pub fn look(&mut self, running: &[Running]) -> Option<(Look, Vec<Process>)> {
        self.system.refresh_cpu_usage();
        self.system.refresh_memory();
        self.networks.refresh(true);
        let me = std::process::id();
        let mut pids: Vec<Pid> = running.iter().map(|r| r.pid).chain([me]).map(Pid::from_u32).collect();
        // The library takes a process named twice for a dead one.
        pids.sort();
        pids.dedup();
        self.system.refresh_processes_specifics(
            ProcessesToUpdate::Some(&pids),
            true,
            ProcessRefreshKind::nothing().with_cpu().with_memory().without_tasks(),
        );

        let mut counted = HashMap::new();
        let processes = running
            .iter()
            .filter_map(|r| {
                let p = self.system.process(Pid::from_u32(r.pid))?;
                let total = p.accumulated_cpu_time();
                let before = self.counted.get(&r.pid).copied().unwrap_or(0);
                counted.insert(r.pid, total);
                Some(Process {
                    tenant_id: r.tenant_id.clone(),
                    // A number taken over by a new process starts from nothing.
                    cpu_ms: if total >= before { total - before } else { total },
                    memory: p.memory(),
                    files: open_files(r.pid),
                })
            })
            .collect();
        self.counted = counted;

        let (disk_used, disk_total) = disk(&self.data_dir).unwrap_or_default();
        let (net_in, net_out) = self
            .networks
            .iter()
            // The way between this program and the sites is not traffic.
            .filter(|(name, _)| !["lo", "docker", "veth", "br-", "virbr", "utun"].iter().any(|p| name.starts_with(p)))
            .fold((0, 0), |(i, o), (_, n)| (i + n.received(), o + n.transmitted()));
        let look = Look {
            cpu: self.system.global_cpu_usage() as f64,
            cores: self.system.cpus().len().max(1),
            load: System::load_average().one,
            memory_used: self.system.used_memory(),
            memory_total: self.system.total_memory(),
            disk_used,
            disk_total,
            net_in,
            net_out,
            own_memory: self.system.process(Pid::from_u32(me)).map(|p| p.memory()).unwrap_or(0),
        };
        std::mem::replace(&mut self.looked, true).then_some((look, processes))
    }
}

#[cfg(target_os = "linux")]
fn open_files(pid: u32) -> u64 {
    std::fs::read_dir(format!("/proc/{pid}/fd")).map(|d| d.count() as u64).unwrap_or(0)
}

#[cfg(not(target_os = "linux"))]
fn open_files(_pid: u32) -> u64 {
    0
}

/// `(used, total)` of the disk `path` is on.
pub fn disk(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: a valid, terminated path and a struct of the right type to fill.
    if unsafe { libc::statvfs(c.as_ptr(), &mut s) } != 0 {
        return None;
    }
    #[allow(clippy::unnecessary_cast)]
    let (unit, blocks, free) = (s.f_frsize as u64, s.f_blocks as u64, s.f_bavail as u64);
    Some((blocks.saturating_sub(free) * unit, blocks * unit))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_sees_this_machine_and_a_process_on_it() {
        let mut m = Machine::new(Path::new("/"));
        let me = Running { tenant_id: "me".into(), port: 1, pid: std::process::id(), started_at: String::new() };
        assert!(m.look(std::slice::from_ref(&me)).is_none(), "the first look has nothing to compare with");
        let until = std::time::Instant::now() + std::time::Duration::from_millis(400);
        let mut n = 0u64;
        while std::time::Instant::now() < until {
            n = n.wrapping_mul(31).wrapping_add(7);
        }
        std::hint::black_box(n);
        let gone = Running { tenant_id: "gone".into(), pid: 4_000_000, ..me.clone() };
        let (look, processes) = m.look(&[me, gone]).unwrap();
        assert!(look.memory_total > look.memory_used && look.memory_used > 0);
        assert!(look.disk_total > look.disk_used && look.disk_used > 0);
        assert_eq!(processes.len(), 1);
        assert!(processes[0].cpu_ms >= 100 && processes[0].cpu_ms < 60_000, "{:?}", processes[0]);
        assert!(processes[0].memory > 1_000_000);
    }
}
