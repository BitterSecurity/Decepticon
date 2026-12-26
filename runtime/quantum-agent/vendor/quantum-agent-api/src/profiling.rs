//! CPU profiles of the server process (`/profile`): sampled in-process with `pprof` and rendered
//! as a flamegraph SVG.

use std::time::Duration;

/// Sample the process for `seconds` and return the flamegraph (SVG).
pub async fn flamegraph(seconds: u64) -> Result<Vec<u8>, String> {
    tokio::task::spawn_blocking(move || {
        let guard = pprof::ProfilerGuardBuilder::default()
            .frequency(99)
            .blocklist(&["libc", "libgcc", "pthread", "vdso"])
            .build()
            .map_err(|e| e.to_string())?;
        std::thread::sleep(Duration::from_secs(seconds));
        let report = guard.report().build().map_err(|e| e.to_string())?;
        let mut svg = Vec::new();
        report.flamegraph(&mut svg).map_err(|e| e.to_string())?;
        Ok(svg)
    })
    .await
    .map_err(|e| e.to_string())?
}
