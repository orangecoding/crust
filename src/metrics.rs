//! CPU, memory and network figures for the status bar, read straight from the kernel.

use std::collections::HashMap;
use std::ffi::CStr;
use std::mem;
use std::time::Instant;

/// One reading. CPU is a share from 0 to 1, memory is in bytes, network in bytes per second.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Sample {
    pub cpu: f64,
    pub mem_used: u64,
    pub mem_total: u64,
    pub down: f64,
    pub up: f64,
}

type Counters = HashMap<String, (u32, u32)>;

#[derive(Default)]
pub struct Sampler {
    ticks: Option<[u32; 4]>,
    net: Option<(Instant, Counters)>,
}

impl Sampler {
    /// CPU and network compare against the previous call, so the first one reports zero for them.
    pub fn sample(&mut self) -> Sample {
        let mut s = Sample {
            mem_total: memory_total(),
            ..Default::default()
        };
        s.mem_used = memory_used().unwrap_or(0);

        if let Some(now) = cpu_ticks() {
            if let Some(before) = self.ticks {
                s.cpu = cpu_share(before, now);
            }
            self.ticks = Some(now);
        }

        let (at, counters) = (Instant::now(), interface_counters());
        if let Some((before_at, before)) = &self.net {
            let secs = at.duration_since(*before_at).as_secs_f64().max(0.001);
            let (down, up) = traffic(before, &counters);
            s.down = down as f64 / secs;
            s.up = up as f64 / secs;
        }
        self.net = Some((at, counters));
        s
    }

    /// Forgets the last reading, for use after a pause. Otherwise the first value afterwards would
    /// be an average over the whole pause.
    pub fn restart(&mut self) {
        *self = Sampler::default();
    }
}

/// Tick order is the kernel's: user, system, idle, nice.
fn cpu_share(before: [u32; 4], now: [u32; 4]) -> f64 {
    let delta: Vec<u64> = (0..4)
        .map(|i| now[i].wrapping_sub(before[i]) as u64)
        .collect();
    let total: u64 = delta.iter().sum();
    if total == 0 {
        0.0
    } else {
        (total - delta[2]) as f64 / total as f64
    }
}

/// Bytes received and sent since `before`. The kernel counters are 32 bits wide and wrap around.
fn traffic(before: &Counters, now: &Counters) -> (u64, u64) {
    now.iter().fold((0, 0), |(down, up), (name, &(rx, tx))| {
        match before.get(name) {
            Some(&(brx, btx)) => (
                down + rx.wrapping_sub(brx) as u64,
                up + tx.wrapping_sub(btx) as u64,
            ),
            None => (down, up),
        }
    })
}

unsafe extern "C" {
    fn mach_host_self() -> u32;
    fn host_statistics(host: u32, flavor: i32, info: *mut i32, count: *mut u32) -> i32;
    fn host_statistics64(host: u32, flavor: i32, info: *mut i32, count: *mut u32) -> i32;
}

const HOST_CPU_LOAD_INFO: i32 = 3;
const HOST_VM_INFO64: i32 = 4;

/// `mach_host_self` hands out a new port reference on each call, so it is asked only once.
fn host() -> u32 {
    use std::sync::OnceLock;
    static HOST: OnceLock<u32> = OnceLock::new();
    *HOST.get_or_init(|| unsafe { mach_host_self() })
}

fn cpu_ticks() -> Option<[u32; 4]> {
    let mut ticks = [0u32; 4];
    let mut count = 4;
    let rc = unsafe {
        host_statistics(
            host(),
            HOST_CPU_LOAD_INFO,
            ticks.as_mut_ptr().cast(),
            &mut count,
        )
    };
    (rc == 0).then_some(ticks)
}

/// What Activity Monitor calls "Memory Used": app memory, wired and compressed.
fn memory_used() -> Option<u64> {
    let mut vm: libc::vm_statistics64 = unsafe { mem::zeroed() };
    let mut count = (mem::size_of_val(&vm) / 4) as u32;
    let rc = unsafe { host_statistics64(host(), HOST_VM_INFO64, (&raw mut vm).cast(), &mut count) };
    if rc != 0 {
        return None;
    }
    let app = (vm.internal_page_count as u64).saturating_sub(vm.purgeable_count as u64);
    let pages = app + vm.wire_count as u64 + vm.compressor_page_count as u64;
    Some(pages * unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as u64)
}

fn memory_total() -> u64 {
    let (mut total, mut len) = (0u64, mem::size_of::<u64>());
    unsafe {
        let out = (&raw mut total).cast();
        libc::sysctlbyname(
            c"hw.memsize".as_ptr(),
            out,
            &mut len,
            std::ptr::null_mut(),
            0,
        );
    }
    total
}

/// Received and sent bytes per physical interface. Tunnels and bridges are left out because their
/// traffic also passes through a physical one and would count twice.
fn interface_counters() -> Counters {
    let mut out = Counters::new();
    let mut list: *mut libc::ifaddrs = std::ptr::null_mut();
    unsafe {
        if libc::getifaddrs(&mut list) != 0 {
            return out;
        }
        let mut cur = list;
        while let Some(ifa) = cur.as_ref() {
            let is_link = ifa
                .ifa_addr
                .as_ref()
                .is_some_and(|a| a.sa_family as i32 == libc::AF_LINK);
            if is_link && !ifa.ifa_data.is_null() {
                let name = CStr::from_ptr(ifa.ifa_name).to_string_lossy();
                if name.starts_with("en") {
                    let data = &*ifa.ifa_data.cast::<libc::if_data>();
                    out.insert(name.into_owned(), (data.ifi_ibytes, data.ifi_obytes));
                }
            }
            cur = ifa.ifa_next;
        }
        libc::freeifaddrs(list);
    }
    out
}

/// "5.1 kB", "31 GB". Network speeds count in thousands, memory in 1024s.
pub fn format_bytes(bytes: f64, base: f64) -> String {
    let mut value = bytes.max(0.0);
    let mut unit = 0;
    // 999.5 would be printed as "1000", so it already moves on to the next unit.
    while value >= base.min(999.5) && unit < 4 {
        value /= base;
        unit += 1;
    }
    let name = ["B", "kB", "MB", "GB", "TB"][unit];
    if unit == 0 || value >= 9.95 {
        format!("{value:.0} {name}")
    } else {
        format!("{value:.1} {name}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_like_the_status_bar_shows_it() {
        assert_eq!(format_bytes(0.0, 1000.0), "0 B");
        assert_eq!(format_bytes(5_100.0, 1000.0), "5.1 kB");
        assert_eq!(format_bytes(999.7, 1000.0), "1.0 kB");
        assert_eq!(format_bytes(12_345_678.0, 1000.0), "12 MB");
        assert_eq!(format_bytes(31.2 * 1024f64.powi(3), 1024.0), "31 GB");
        assert_eq!(format_bytes(9.97 * 1024f64.powi(3), 1024.0), "10 GB");
    }

    #[test]
    fn cpu_share_ignores_idle_ticks_and_survives_wrapping() {
        assert_eq!(cpu_share([0, 0, 0, 0], [10, 10, 80, 0]), 0.2);
        assert_eq!(cpu_share([5; 4], [5; 4]), 0.0);
        assert_eq!(cpu_share([u32::MAX - 4, 0, 0, 0], [5, 0, 10, 0]), 0.5);
    }

    #[test]
    fn traffic_handles_wrapping_and_new_interfaces() {
        let before = Counters::from([("en0".into(), (u32::MAX - 9, 100))]);
        let now = Counters::from([("en0".into(), (90, 150)), ("en5".into(), (7_000, 7_000))]);
        assert_eq!(traffic(&before, &now), (100, 50));
    }

    #[test]
    fn reads_plausible_values_from_this_machine() {
        let mut sampler = Sampler::default();
        sampler.sample();
        std::thread::sleep(std::time::Duration::from_millis(120));
        let s = sampler.sample();
        assert!((0.0..=1.0).contains(&s.cpu));
        assert!(s.mem_used > 100 << 20 && s.mem_used <= s.mem_total, "{s:?}");
    }
}
