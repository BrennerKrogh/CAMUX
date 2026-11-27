//! Reads CPU, memory, network throughput and local addresses from the system.

use std::ffi::CStr;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, UdpSocket};
use std::time::Instant;

use sysinfo::{Networks, System};

#[derive(Clone, Debug, Default)]
pub struct CpuSample {
    /// Average across all cores, 0.0..=1.0.
    pub total: f32,
    /// One entry per logical core, 0.0..=1.0.
    pub per_core: Vec<f32>,
    /// 1, 5 and 15 minute load averages.
    pub load_average: Option<[f64; 3]>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MemoryPressure {
    #[default]
    Normal,
    Warning,
    Critical,
}

/// Byte counts. `app + wired + compressed` is what Activity Monitor reports
/// as "Memory Used"; `cached` is reclaimable file cache.
#[derive(Clone, Copy, Debug, Default)]
pub struct MemorySample {
    pub total: u64,
    pub app: u64,
    pub wired: u64,
    pub compressed: u64,
    pub cached: u64,
    pub swap_used: u64,
    pub swap_total: u64,
    pub pressure: MemoryPressure,
}

impl MemorySample {
    pub fn used(&self) -> u64 {
        self.app + self.wired + self.compressed
    }

    pub fn free(&self) -> u64 {
        self.total.saturating_sub(self.used() + self.cached)
    }

    pub fn used_fraction(&self) -> f32 {
        if self.total == 0 {
            0.0
        } else {
            (self.used() as f64 / self.total as f64) as f32
        }
    }
}

/// Traffic on physical interfaces (`en*`). Tunnels are left out so VPN
/// traffic is not counted twice.
#[derive(Clone, Copy, Debug, Default)]
pub struct NetworkSample {
    /// Bytes per second.
    pub down: f64,
    /// Bytes per second.
    pub up: f64,
    pub total_down: u64,
    pub total_up: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InterfaceAddrs {
    pub name: String,
    /// Carries the default route.
    pub primary: bool,
    pub ipv4: Vec<Ipv4Addr>,
    /// Link-local addresses are omitted.
    pub ipv6: Vec<Ipv6Addr>,
}

#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub cpu: CpuSample,
    pub memory: MemorySample,
    pub network: NetworkSample,
    /// Interfaces that have an address, primary first.
    pub interfaces: Vec<InterfaceAddrs>,
}

pub struct Sampler {
    system: System,
    networks: Networks,
    page_size: u64,
    last_refresh: Instant,
}

impl Sampler {
    /// CPU usage and network rates are measured between refreshes, so this
    /// takes the first reading; call [`Self::sample`] after an interval.
    pub fn new() -> Result<Self, sysinfo::Error> {
        let mut system = System::new()?;
        system.refresh_cpu_usage();
        let networks = Networks::new_with_refreshed_list()?;
        Ok(Self {
            system,
            networks,
            page_size: page_size(),
            last_refresh: Instant::now(),
        })
    }

    /// Restarts the measurement interval without producing a sample. Use after
    /// a pause so the next sample does not average over the pause.
    pub fn rebaseline(&mut self) {
        self.system.refresh_cpu_usage();
        self.networks.refresh(true);
        self.last_refresh = Instant::now();
    }

    pub fn sample(&mut self) -> Snapshot {
        let elapsed = self.last_refresh.elapsed().as_secs_f64().max(1e-3);
        self.system.refresh_cpu_usage();
        self.system.refresh_memory();
        self.networks.refresh(true);
        self.last_refresh = Instant::now();

        Snapshot {
            cpu: self.cpu(),
            memory: self.memory(),
            network: self.network(elapsed),
            interfaces: self.interfaces(),
        }
    }

    fn cpu(&self) -> CpuSample {
        let per_core: Vec<f32> = self
            .system
            .cpus()
            .iter()
            .map(|cpu| (cpu.usage() / 100.0).clamp(0.0, 1.0))
            .collect();
        let total = if per_core.is_empty() {
            0.0
        } else {
            per_core.iter().sum::<f32>() / per_core.len() as f32
        };
        let load_average = System::load_average()
            .ok()
            .map(|load| [load.one, load.five, load.fifteen]);
        CpuSample {
            total,
            per_core,
            load_average,
        }
    }

    fn memory(&self) -> MemorySample {
        let mut sample = MemorySample {
            total: self.system.total_memory(),
            swap_used: self.system.used_swap(),
            swap_total: self.system.total_swap(),
            pressure: memory_pressure(),
            ..Default::default()
        };
        if let Some(vm) = vm_statistics() {
            let pages = |count: u32| u64::from(count) * self.page_size;
            sample.app = pages(vm.internal_page_count.saturating_sub(vm.purgeable_count));
            sample.wired = pages(vm.wire_count);
            sample.compressed = pages(vm.compressor_page_count);
            sample.cached = pages(vm.external_page_count) + pages(vm.purgeable_count);
        }
        sample
    }

    fn network(&self, elapsed_secs: f64) -> NetworkSample {
        let mut sample = NetworkSample::default();
        let (mut received, mut transmitted) = (0u64, 0u64);
        for (name, data) in &self.networks {
            if !is_physical(&name.to_string_lossy()) {
                continue;
            }
            received += data.received();
            transmitted += data.transmitted();
            sample.total_down += data.total_received();
            sample.total_up += data.total_transmitted();
        }
        sample.down = received as f64 / elapsed_secs;
        sample.up = transmitted as f64 / elapsed_secs;
        sample
    }

    fn interfaces(&self) -> Vec<InterfaceAddrs> {
        let primary = primary_ipv4();
        let mut list: Vec<InterfaceAddrs> = (&self.networks)
            .into_iter()
            .filter_map(|(name, data)| {
                let mut ipv4 = Vec::new();
                let mut ipv6 = Vec::new();
                for network in data.ip_networks() {
                    match network.addr {
                        IpAddr::V4(addr) if !addr.is_loopback() => ipv4.push(addr),
                        IpAddr::V6(addr)
                            if !addr.is_loopback() && !addr.is_unicast_link_local() =>
                        {
                            ipv6.push(addr)
                        }
                        _ => {}
                    }
                }
                if ipv4.is_empty() && ipv6.is_empty() {
                    return None;
                }
                ipv4.sort();
                ipv4.dedup();
                ipv6.sort();
                ipv6.dedup();
                Some(InterfaceAddrs {
                    name: name.to_string_lossy().into_owned(),
                    primary: primary.is_some_and(|addr| ipv4.contains(&addr)),
                    ipv4,
                    ipv6,
                })
            })
            .collect();
        list.sort_by(|a, b| b.primary.cmp(&a.primary).then_with(|| a.name.cmp(&b.name)));
        list
    }
}

fn is_physical(interface: &str) -> bool {
    interface.starts_with("en")
}

/// The local IPv4 address the routing table would pick for internet traffic.
/// Connecting a UDP socket only selects a route; no packet is sent.
fn primary_ipv4() -> Option<Ipv4Addr> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    socket.connect((Ipv4Addr::new(1, 1, 1, 1), 80)).ok()?;
    match socket.local_addr().ok()?.ip() {
        IpAddr::V4(addr) if !addr.is_unspecified() => Some(addr),
        _ => None,
    }
}

fn page_size() -> u64 {
    // SAFETY: sysconf has no preconditions.
    let size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    u64::try_from(size).unwrap_or(16384)
}

fn vm_statistics() -> Option<libc::vm_statistics64> {
    let mut stats = std::mem::MaybeUninit::<libc::vm_statistics64>::zeroed();
    let mut count = libc::HOST_VM_INFO64_COUNT;
    // SAFETY: `stats` is a writable buffer of `count` integers, which is what
    // HOST_VM_INFO64 expects; the kernel writes at most `count` of them.
    #[allow(deprecated)]
    let result = unsafe {
        libc::host_statistics64(
            libc::mach_host_self(),
            libc::HOST_VM_INFO64,
            stats.as_mut_ptr().cast(),
            &mut count,
        )
    };
    // SAFETY: the buffer was zero-initialised and every field is an integer.
    (result == libc::KERN_SUCCESS).then(|| unsafe { stats.assume_init() })
}

fn memory_pressure() -> MemoryPressure {
    // The kernel reports 1 (normal), 2 (warning) or 4 (critical).
    match sysctl_i32(c"kern.memorystatus_vm_pressure_level") {
        Some(4) => MemoryPressure::Critical,
        Some(2) => MemoryPressure::Warning,
        _ => MemoryPressure::Normal,
    }
}

fn sysctl_i32(name: &CStr) -> Option<i32> {
    let mut value: i32 = 0;
    let mut len = size_of::<i32>();
    // SAFETY: `value` is a writable buffer of `len` bytes and `name` is
    // NUL-terminated.
    let result = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            (&raw mut value).cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    (result == 0 && len == size_of::<i32>()).then_some(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn sample_after_interval() -> Snapshot {
        let mut sampler = Sampler::new().expect("sampler starts");
        std::thread::sleep(Duration::from_millis(300));
        sampler.sample()
    }

    #[test]
    fn cpu_is_within_range() {
        let cpu = sample_after_interval().cpu;
        assert!(!cpu.per_core.is_empty());
        assert!((0.0..=1.0).contains(&cpu.total));
        assert!(cpu.per_core.iter().all(|usage| (0.0..=1.0).contains(usage)));
        assert!(cpu.load_average.is_some());
    }

    #[test]
    fn memory_parts_fit_in_total() {
        let memory = sample_after_interval().memory;
        assert!(memory.total > 0);
        assert!(memory.app > 0 && memory.wired > 0);
        assert!(memory.used() + memory.cached <= memory.total);
        assert!(memory.swap_used <= memory.swap_total);
    }

    #[test]
    fn network_rates_are_finite() {
        let network = sample_after_interval().network;
        assert!(network.down.is_finite() && network.down >= 0.0);
        assert!(network.up.is_finite() && network.up >= 0.0);
    }

    #[test]
    fn at_most_one_primary_interface() {
        let interfaces = sample_after_interval().interfaces;
        assert!(interfaces.iter().filter(|i| i.primary).count() <= 1);
        if let Some(position) = interfaces.iter().position(|i| i.primary) {
            assert_eq!(position, 0);
        }
    }

    /// Prints one snapshot for comparison with `vm_stat`, `top` and `ifconfig`:
    /// `cargo test print_snapshot -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn print_snapshot() {
        println!("{:#?}", sample_after_interval());
    }
}
