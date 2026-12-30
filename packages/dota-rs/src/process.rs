//! What this process uses, as Linux reports it.

use std::fs;

/// Always 100 ticks per second on x86 and ARM.
const MICROS_PER_TICK: u64 = 10_000;

/// CPU time since the start, in microseconds. Includes threads that have ended.
pub fn cpu_micros() -> u64 {
    let stat = fs::read_to_string("/proc/self/stat").unwrap_or_default();
    // The program name before the last bracket may contain spaces.
    let fields = stat.rsplit_once(')').map_or("", |(_, fields)| fields);
    let ticks = fields.split_whitespace().skip(11).take(2).filter_map(|n| n.parse::<u64>().ok());
    ticks.sum::<u64>() * MICROS_PER_TICK
}

pub struct Memory {
    pub resident: u64,
    /// The part that is not backed by files, which is mostly the heap.
    pub anonymous: u64,
}

/// In bytes.
pub fn memory() -> Memory {
    let status = fs::read_to_string("/proc/self/status").unwrap_or_default();
    let read = |name: &str| {
        let line = status.lines().find_map(|line| line.strip_prefix(name));
        let kib = line.and_then(|line| line.split_whitespace().next()?.parse::<u64>().ok());
        kib.unwrap_or_default() * 1024
    };
    Memory { resident: read("VmRSS:"), anonymous: read("RssAnon:") }
}

/// Open connections, including the listening one.
pub fn sockets() -> usize {
    let files = fs::read_dir("/proc/self/fd").into_iter().flatten().flatten();
    let targets = files.filter_map(|file| fs::read_link(file.path()).ok());
    targets.filter(|target| target.to_string_lossy().starts_with("socket:")).count()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::time::{Duration, Instant};

    #[test]
    fn measures_this_process() {
        let before = cpu_micros();
        let started = Instant::now();
        while started.elapsed() < Duration::from_millis(60) {
            std::hint::spin_loop();
        }
        assert!(cpu_micros() > before);
        let Memory { resident, anonymous } = memory();
        assert!(anonymous > 0 && resident > anonymous);
        let _listener = TcpListener::bind("127.0.0.1:0").unwrap();
        assert!(sockets() >= 1);
    }
}
