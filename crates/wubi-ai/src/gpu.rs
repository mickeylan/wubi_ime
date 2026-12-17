//! GPU memory discovery for the preload policy.
//!
//! DXGI is only asked for adapter memory counters; no GPU work is submitted.
//! A machine without DXGI, without a dedicated adapter, or whose free memory
//! cannot be read is treated as unknown and keeps the on-demand behaviour.

use windows::core::Interface;
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIFactory1, IDXGIAdapter3, DXGI_ADAPTER_FLAG_SOFTWARE,
    DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_QUERY_VIDEO_MEMORY_INFO,
};

/// One dedicated GPU's total and currently available video memory, in bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GpuMemory {
    pub total: u64,
    pub available: u64,
}

/// This AI service process's dedicated video memory as reported by DXGI.
/// `used` is the process-local `CurrentUsage`; it is not a system-wide total.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProcessVram {
    pub adapter_total: u64,
    pub budget: u64,
    pub used: u64,
}

/// Preloading is only considered on an 8 GiB card, so a 4 GiB card keeps the
/// on-demand path even when it happens to be idle.
const PRELOAD_MIN_TOTAL: u64 = 8 << 30;
/// Room for the context, compute buffers and the driver on top of the weights.
const PRELOAD_HEADROOM: u64 = 2 << 30;

/// The dedicated adapter with the most video memory, or `None` when that
/// cannot be established (no adapter, no DXGI, or no queryable budget).
pub fn detect() -> Option<GpuMemory> {
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        let mut best: Option<GpuMemory> = None;
        // Enumeration ends with an error; the bound guards a misbehaving driver.
        for index in 0..16 {
            let Ok(adapter) = factory.EnumAdapters1(index) else { break };
            let Ok(desc) = adapter.GetDesc1() else { continue };
            if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0
                || desc.DedicatedVideoMemory == 0
            {
                continue;
            }
            let total = desc.DedicatedVideoMemory as u64;
            // A failed query leaves this adapter at 0 available, so it can
            // never satisfy the free-memory check.
            let available = adapter
                .cast::<IDXGIAdapter3>()
                .ok()
                .and_then(|adapter| {
                    let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
                    adapter
                        .QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut info)
                        .ok()?;
                    Some(info.Budget.saturating_sub(info.CurrentUsage))
                })
                .unwrap_or(0);
            let candidate = GpuMemory { total, available };
            if best.is_none_or(|best| candidate.total > best.total) {
                best = Some(candidate);
            }
        }
        best
    }
}

/// Reads the process-local dedicated VRAM usage from the same largest
/// dedicated adapter the preload policy uses. A missing adapter or a failed
/// query returns `None`: callers must show that as unknown, never as zero.
pub fn process_usage() -> Option<ProcessVram> {
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        let mut best_total = 0u64;
        let mut best: Option<IDXGIAdapter3> = None;
        for index in 0..16 {
            let Ok(adapter) = factory.EnumAdapters1(index) else {
                break;
            };
            let Ok(desc) = adapter.GetDesc1() else {
                continue;
            };
            if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0
                || desc.DedicatedVideoMemory == 0
            {
                continue;
            }
            let total = desc.DedicatedVideoMemory as u64;
            // The largest adapter is the one the policy would use. If its
            // usage interface is missing, report unknown rather than reading a
            // smaller card and presenting it as this process's usage.
            if total > best_total {
                best_total = total;
                best = adapter.cast::<IDXGIAdapter3>().ok();
            }
        }
        let adapter = best?;
        let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        adapter
            .QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut info)
            .ok()?;
        Some(ProcessVram {
            adapter_total: best_total,
            budget: info.Budget,
            used: info.CurrentUsage,
        })
    }
}

/// Whether the model should be loaded at startup and kept resident.
///
/// CPU-only mode, a missing GPU backend, an unknown or small GPU, and a model
/// that is absent all fall back to loading on the first translation and
/// freeing after the idle deadline.
pub fn preload_allowed(
    cpu_only: bool,
    gpu_backend: bool,
    gpu: Option<GpuMemory>,
    model_bytes: u64,
) -> bool {
    if cpu_only || !gpu_backend || model_bytes == 0 {
        return false;
    }
    gpu.is_some_and(|gpu| {
        gpu.total >= PRELOAD_MIN_TOTAL
            && gpu.available >= model_bytes.saturating_add(PRELOAD_HEADROOM)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const MODEL: u64 = 2 << 30;

    #[test]
    fn a_large_idle_gpu_preloads() {
        let gpu = GpuMemory { total: 8 << 30, available: 6 << 30 };
        assert!(preload_allowed(false, true, Some(gpu), MODEL));
        let gpu = GpuMemory { total: 12 << 30, available: 9 << 30 };
        assert!(preload_allowed(false, true, Some(gpu), MODEL));
    }

    #[test]
    fn small_cpu_and_unknown_gpus_load_on_demand() {
        let big = GpuMemory { total: 8 << 30, available: 7 << 30 };
        let small = GpuMemory { total: 4 << 30, available: 4 << 30 };
        assert!(!preload_allowed(true, true, Some(big), MODEL), "CPU-only setting");
        assert!(!preload_allowed(false, false, Some(big), MODEL), "no GPU backend");
        assert!(!preload_allowed(false, true, None, MODEL), "unknown VRAM");
        assert!(!preload_allowed(false, true, Some(small), MODEL), "4 GiB card");
    }

    #[test]
    fn insufficient_free_memory_or_no_model_loads_on_demand() {
        let crowded = GpuMemory { total: 8 << 30, available: 3 << 30 };
        assert!(!preload_allowed(false, true, Some(crowded), MODEL));
        let idle = GpuMemory { total: 8 << 30, available: 6 << 30 };
        assert!(!preload_allowed(false, true, Some(idle), 0), "model missing");
        // The free check scales with the model, so a large file is refused.
        assert!(!preload_allowed(false, true, Some(idle), 5 << 30));
    }
}
