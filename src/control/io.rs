//! --limit "io N" uses the busiest device over the most recent interval.
//! Unlike --limit mem, this admission check never terminates existing jobs.
use anyhow::{Context, Result, ensure};
use std::{process::Stdio, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::Command,
    sync::Mutex,
    time::{Instant, timeout},
};

const INTERVAL: Duration = Duration::from_secs(1);
const PROBE_TIMEOUT: Duration = Duration::from_secs(4);
const MAX_BYTES: u64 = 8 * 1024 * 1024;

struct Sample {
    when: Instant,
    busy: Option<f64>,
    #[cfg(any(target_os = "linux", test))]
    counters: Option<linux::Counters>,
}

impl Sample {
    fn fresh(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.when) < INTERVAL
    }

    fn admission(&self, threshold: f64) -> i32 {
        // Defer admission until a full interval is available. GNU accepts
        // equality and only blocks when the maximum exceeds the limit.
        i32::from(self.busy.is_none_or(|busy| busy > threshold))
    }
}

pub(super) async fn limit(value: &str) -> Result<i32> {
    let n = value
        .strip_suffix('%')
        .unwrap_or(value)
        .parse::<f64>()
        .context("expected a percentage for --limit io")?;
    ensure!(n.is_finite() && n >= 0., "invalid --limit io percentage");
    if n >= 100. {
        return Ok(0);
    }
    // Reuse measurements across the scheduler's admission and pressure checks.
    // Cache the measurement, not the decision for a particular threshold.
    static LAST: Mutex<Option<Sample>> = Mutex::const_new(None);
    let mut last = LAST.lock().await;
    if let Some(sample) = last.as_ref()
        && sample.fresh(Instant::now())
    {
        return Ok(sample.admission(n));
    }
    let sample = timeout(PROBE_TIMEOUT, measure(last.as_ref()))
        .await
        .context("--limit io measurement timed out")??;
    let code = sample.admission(n);
    *last = Some(sample);
    Ok(code)
}

async fn bounded(input: impl AsyncRead + Unpin) -> Result<String> {
    let mut output = Vec::new();
    input.take(MAX_BYTES + 1).read_to_end(&mut output).await?;
    ensure!(
        output.len() as u64 <= MAX_BYTES,
        "--limit io measurement is too large"
    );
    Ok(String::from_utf8_lossy(&output).into_owned())
}

async fn measure(_previous: Option<&Sample>) -> Result<Sample> {
    #[cfg(target_os = "linux")]
    if let Ok(file) = tokio::fs::File::open("/proc/diskstats").await {
        let text = bounded(file).await?;
        let counters = linux::parse(&text);
        if !counters.is_empty() {
            return Ok(linux::sample(_previous, Instant::now(), counters));
        }
    }

    // Use the last interval, not the first report averaged since boot.
    // kill_on_drop covers both the deadline and scheduler cancellation.
    let mut child = Command::new("iostat")
        .args(["-x", "1", "2"])
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .context("--limit io requires /proc/diskstats or an extended iostat")?;
    let text = bounded(child.stdout.take().context("missing iostat stdout")?).await?;
    ensure!(
        child.wait().await?.success(),
        "--limit io requires support for iostat -x 1 2"
    );
    Ok(Sample {
        when: Instant::now(),
        busy: Some(iostat(&text)?),
        #[cfg(any(target_os = "linux", test))]
        counters: None,
    })
}

fn iostat(text: &str) -> Result<f64> {
    let mut column = None;
    let mut max: Option<f64> = None;
    for line in text.lines() {
        let mut fields = line.split_ascii_whitespace();
        if let Some(idx) = fields
            .clone()
            .position(|s| matches!(s, "%util" | "%b" | "%busy"))
        {
            column = Some(idx);
            max = None;
        } else if let Some(index) = column
            && let Some(value) = fields.nth(index).and_then(|s| s.parse::<f64>().ok())
            && value.is_finite()
            && value >= 0.
        {
            max = Some(max.unwrap_or_default().max(value.min(100.)));
        }
    }
    max.context("--limit io: iostat did not report disk utilization (%util or %b)")
}

#[cfg(any(target_os = "linux", test))]
mod linux {
    use super::{Instant, Sample};
    use std::collections::HashMap;

    pub(super) type Counters = HashMap<(u32, u32), u64>;

    pub(super) fn parse(text: &str) -> Counters {
        text.lines()
            .filter_map(|line| {
                let mut fields = line.split_ascii_whitespace();
                let major = fields.next()?.parse().ok()?;
                let minor = fields.next()?.parse().ok()?;
                // Column 13 (1-based) is milliseconds with I/O in progress, not
                // the weighted duration, which can exceed wall time by design.
                let busy_ms = fields.nth(10)?.parse().ok()?;
                Some(((major, minor), busy_ms))
            })
            .collect()
    }

    pub(super) fn sample(previous: Option<&Sample>, when: Instant, counters: Counters) -> Sample {
        let busy = previous.and_then(|old| {
            let before = old.counters.as_ref()?;
            let elapsed = when.checked_duration_since(old.when)?.as_secs_f64();
            let peak = counters
                .iter()
                .filter_map(|(disk, current)| current.checked_sub(*before.get(disk)?))
                .max()?;
            Some((peak as f64 / (10. * elapsed)).min(100.))
        });
        Sample {
            when,
            busy,
            counters: Some(counters),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn procfs_uses_elapsed_time_and_busiest_device() {
        let start = Instant::now();
        let first = linux::parse(
            "8 0 sda 1 2 3 4 5 6 7 8 9 1234 12000 2 3 4\n8 1 sdb 0 0 0 0 0 0 0 0 1 400 500\n",
        );
        assert_eq!(first[&(8, 0)], 1234);
        let a = linux::sample(None, start, first);
        assert_eq!(a.admission(99.), 1);
        assert!(a.fresh(start + Duration::from_millis(999)));
        assert!(!a.fresh(start + INTERVAL));
        let counters = [((8, 0), 1534), ((8, 1), 1600), ((8, 2), 99999)].into();
        let b = linux::sample(Some(&a), start + 2 * INTERVAL, counters);
        assert_eq!(b.busy, Some(60.));
        assert_eq!(b.admission(60.), 0);
        assert_eq!(b.admission(59.9), 1);
        let reset = linux::sample(Some(&b), start + 3 * INTERVAL, [((8, 1), 0)].into());
        assert_eq!(reset.busy, None);
    }

    #[test]
    fn iostat_uses_last_device_report_and_named_column() {
        let text =
            "Device: tps %util\nsda 1 99\n\nDevice: tps %util other\nsda 1 25.7 99\nsdb 2 12 98";
        assert_eq!(iostat(text).unwrap(), 25.7);
        assert_eq!(iostat("device r/s %b\nda0 1 15").unwrap(), 15.);
        assert!(iostat("disk0\nKB/t tps MB/s\n1 2 3").is_err());
        assert!(iostat("Device: %util\nsda 5\nDevice: %util\nsda NaN").is_err());
    }

    #[tokio::test]
    async fn invalid_values_and_unrestricted_thresholds_do_not_start_probes() {
        assert!(limit("NaN").await.is_err());
        assert!(limit("-1").await.is_err());
        assert_eq!(limit("100%").await.unwrap(), 0);
    }
}
