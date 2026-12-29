//! Ends the process before a defect of its own takes the memory of the whole machine: a project
//! needs a few hundred megabytes, a walk that never ends needs all there is.

use std::sync::Once;
use std::time::Duration;

/// A walk that never ends allocates less than a gigabyte in this time.
const INTERVAL: Duration = Duration::from_millis(100);

/// Watches this process until it ends. Commands that answer sooner never see a check.
pub fn watch() {
    static WATCH: Once = Once::new();
    WATCH.call_once(|| {
        let Some(limit) = machine_memory().map(|bytes| bytes / 2) else {
            return;
        };
        // Without the thread the command still answers.
        let _ = std::thread::Builder::new()
            .name("memory-limit".to_owned())
            .spawn(move || {
                let used = wait_until_over(limit);
                eprintln!(
                    "silphscope: stopped at {} MiB of memory, half of this machine; a defect of silphscope, please report the project",
                    used >> 20
                );
                // SAFETY: ends the process at once; no other thread has to give anything back.
                unsafe { libc::_exit(1) }
            });
    });
}

fn wait_until_over(limit: u64) -> u64 {
    loop {
        std::thread::sleep(INTERVAL);
        if let Some(used) = used_memory().filter(|&used| used > limit) {
            return used;
        }
    }
}

fn machine_memory() -> Option<u64> {
    // SAFETY: both calls only read a number of the system.
    let (pages, size) = unsafe {
        (
            libc::sysconf(libc::_SC_PHYS_PAGES),
            libc::sysconf(libc::_SC_PAGESIZE),
        )
    };
    let bytes = u64::try_from(pages).ok()? * u64::try_from(size).ok()?;
    (bytes > 0).then_some(bytes)
}

/// Memory of this process with what the system compressed or moved to the disk.
#[cfg(target_os = "macos")]
fn used_memory() -> Option<u64> {
    let mut usage = std::mem::MaybeUninit::<libc::rusage_info_v4>::zeroed();
    // SAFETY: the buffer has the layout that the flavor names, and zero is valid in every field.
    unsafe {
        let status = libc::proc_pid_rusage(
            libc::getpid(),
            libc::RUSAGE_INFO_V4,
            usage.as_mut_ptr().cast(),
        );
        (status == 0).then(|| usage.assume_init().ri_phys_footprint)
    }
}

#[cfg(not(target_os = "macos"))]
fn used_memory() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let kib = |name: &str| -> Option<u64> {
        let line = status.lines().find_map(|line| line.strip_prefix(name))?;
        line.split_whitespace().next()?.parse().ok()
    };
    Some((kib("RssAnon:")? + kib("VmSwap:").unwrap_or(0)) << 10)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_that_is_held_is_seen() -> std::io::Result<()> {
        const HELD: usize = 200 << 20;
        let machine = machine_memory().ok_or_else(|| std::io::Error::other("machine"))?;
        assert!(machine > 1 << 30);
        let before = used_memory().ok_or_else(|| std::io::Error::other("used"))?;
        assert!(before > 0 && before < machine / 2);
        let waiting = std::thread::spawn(move || wait_until_over(before + (HELD as u64) / 2));
        std::thread::sleep(INTERVAL * 3);
        assert!(!waiting.is_finished());
        let held = std::hint::black_box(vec![1u8; HELD]);
        let seen = waiting.join().map_err(|_| std::io::Error::other("watch"))?;
        assert!(seen > before + (HELD as u64) / 2);
        drop(held);
        Ok(())
    }
}
