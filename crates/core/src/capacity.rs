//! What a runner's memory allows: how many sandboxes run at once, and each one's memory limit. The server enforces
//! it and the desktop app shows it before a runner is set up.

/// Memory kept for the machine itself (sshd, Docker, the control plane, the phone pages): a quarter, at most 1 GB.
const SYSTEM_DIVISOR: u64 = 4;
const SYSTEM_MAX_MB: u64 = 1024;
/// What an idle agent sandbox holds (the harness, the runner, its caches). Sandboxes are counted on this, not on
/// their limit: a build's spike is paid from the machine's free memory and its swap.
const SANDBOX_STEADY_MB: u64 = 768;
/// The most one sandbox may use (its limit), so a build can take more than its steady share.
const SANDBOX_MAX_MB: u64 = 2048;
/// Below this a sandbox can't run an agent at all.
const SANDBOX_FLOOR_MB: u64 = 512;

/// How a runner's memory is shared out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Budget {
    /// Sandboxes that may run at once. A paused sandbox keeps its memory, so it counts too.
    pub slots: usize,
    /// Each sandbox's memory limit. The limits can add up to more than the machine has: the kernel and swap absorb
    /// the peaks, and an agent that runs out is restarted by its next message.
    pub sandbox_mb: u64,
}

/// The budget for a machine with `total_mb` of memory. Unknown memory (0) gets a generous fixed budget.
pub fn budget(total_mb: u64) -> Budget {
    if total_mb == 0 {
        return Budget { slots: 4, sandbox_mb: SANDBOX_MAX_MB };
    }
    let system = (total_mb / SYSTEM_DIVISOR).min(SYSTEM_MAX_MB);
    let usable = total_mb.saturating_sub(system);
    let slots = (usable / SANDBOX_STEADY_MB).max(1);
    let sandbox_mb = usable.clamp(SANDBOX_FLOOR_MB, SANDBOX_MAX_MB);
    Budget { slots: slots as usize, sandbox_mb }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_machine_sets_how_many_sandboxes_fit() {
        // A 512 MB droplet: one sandbox (swap covers the rest of what it uses).
        assert_eq!(budget(458), Budget { slots: 1, sandbox_mb: 512 });
        // 2 GB: two sandboxes at their steady size.
        assert_eq!(budget(2048), Budget { slots: 2, sandbox_mb: 1536 });
        // A "4 GB" VM reports about 3.8 GB: three sandboxes.
        assert_eq!(budget(3800), Budget { slots: 3, sandbox_mb: 2048 });
        // 4 GB: four sandboxes.
        assert_eq!(budget(4096), Budget { slots: 4, sandbox_mb: 2048 });
        // 8 GB: nine sandboxes.
        assert_eq!(budget(8192), Budget { slots: 9, sandbox_mb: 2048 });
        assert_eq!(budget(64 * 1024), Budget { slots: 84, sandbox_mb: 2048 });
        assert_eq!(budget(0), Budget { slots: 4, sandbox_mb: 2048 });
    }

    #[test]
    fn steady_sandboxes_fit_in_what_the_system_leaves() {
        for total in (512..=65_536).step_by(256) {
            let b = budget(total);
            let system = (total / SYSTEM_DIVISOR).min(SYSTEM_MAX_MB);
            assert!(b.slots >= 1);
            if b.slots > 1 {
                assert!(b.slots as u64 * SANDBOX_STEADY_MB <= total - system, "{total} MB: {b:?}");
            }
            assert!((SANDBOX_FLOOR_MB..=SANDBOX_MAX_MB).contains(&b.sandbox_mb), "{total} MB: {b:?}");
        }
    }
}
