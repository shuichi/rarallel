//! Adaptive deadlines and process pressure. Only an executor owns a child
//! handle. The scheduler sends decisions, never a PID that could go stale.
mod io;
use crate::{cli::Options, limits, platform::Group};
use anyhow::{Context, Result, ensure};
use std::{collections::BTreeMap, process::Stdio, time::Duration};
use tokio::{sync::watch, time::Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Decision {
    timeout: Option<Duration>,
    pause: bool,
    end: Option<&'static str>,
}

#[derive(Default)]
struct Median {
    rows: [Vec<Duration>; 3],
    index: usize,
}

impl Median {
    fn observe(&mut self, mut sample: Duration) -> Duration {
        // Three rotating tiers of 999 observations. Retain the lower median
        // for an even-sized partial tier and keep the original rotation order.
        let mut pos = self.index;
        self.index = self.index.wrapping_add(1);
        for row in &mut self.rows {
            let i = pos % 999;
            if i == row.len() {
                row.push(sample)
            } else {
                row[i] = sample;
            }
            let mut copy = row.clone();
            sample = *copy.select_nth_unstable((row.len() - 1) / 2).1;
            pos /= 999;
        }
        sample
    }
}

#[derive(Default)]
pub struct Control {
    tasks: BTreeMap<usize, watch::Sender<Decision>>,
    median: Median,
    deadline: Option<Duration>,
}

fn active_count(bytes: u64, target: u64) -> usize {
    let diff = 2. * target as f64 - bytes as f64;
    if diff <= 0. {
        usize::MAX
    } else {
        ((target as f64 / diff) as usize).saturating_add(1)
    }
}

impl Control {
    pub fn start(&mut self, o: &Options, seq: usize) -> Option<watch::Receiver<Decision>> {
        if o.timeout_factor.is_none()
            && o.memsuspend.is_none()
            && o.memfree.is_none()
            && o.limit.is_none()
        {
            return None;
        }
        let (tx, rx) = watch::channel(Decision {
            timeout: self.deadline.or(o.timeout),
            ..Default::default()
        });
        self.tasks.insert(seq, tx);
        Some(rx)
    }
    pub fn finish(&mut self, o: &Options, seq: usize, elapsed: Duration) {
        if self.tasks.remove(&seq).is_some()
            && let Some(factor) = o.timeout_factor
            && !elapsed.is_zero()
        {
            let value = self.median.observe(elapsed).as_secs_f64() * factor;
            self.deadline = Duration::try_from_secs_f64(value).ok();
            for tx in self.tasks.values() {
                tx.send_modify(|s| s.timeout = self.deadline);
            }
        }
    }
    pub fn pressure(&mut self, o: &Options, limit: i32) -> Result<()> {
        if self.tasks.is_empty() {
            return Ok(());
        }
        let mut run = usize::MAX;
        let mut end = (limit == 2).then_some("limit");
        if o.memfree.is_some() || o.memsuspend.is_some() {
            let free = tokio::task::block_in_place(limits::available_memory)?;
            if let Some(target) = o.memsuspend {
                run = active_count(free, target);
            }
            if o.memfree.is_some_and(|n| free < n / 2) {
                end = Some("mem");
            }
        }
        self.update(run, end);
        Ok(())
    }
    pub fn resume_all(&self) {
        self.update(usize::MAX, None);
    }
    fn update(&self, run: usize, end: Option<&'static str>) {
        let youngest = self.tasks.keys().next_back().copied();
        for (i, (&seq, tx)) in self.tasks.iter().enumerate() {
            tx.send_if_modified(|s| {
                let prev = *s;
                if Some(seq) == youngest && end.is_some() {
                    s.end = end;
                }
                s.pause = i >= run && s.end.is_none();
                *s != prev
            });
        }
    }
}

// Dropping a waiting future during cancellation must never leave a stopped
// process unable to handle the termination sequence.
struct Paused<'a> {
    #[cfg(unix)]
    group: &'a Group,
    #[cfg(not(unix))]
    _group: &'a Group,
    stopped: bool,
}
impl Drop for Paused<'_> {
    fn drop(&mut self) {
        #[cfg(unix)]
        if self.stopped {
            self.group.terminate(libc::SIGCONT);
        }
    }
}

pub async fn wait(
    group: &Group,
    timeout: Option<Duration>,
    mut rx: Option<watch::Receiver<Decision>>,
) -> &'static str {
    let start = Instant::now();
    let mut paused = Paused {
        #[cfg(unix)]
        group,
        #[cfg(not(unix))]
        _group: group,
        stopped: false,
    };
    loop {
        let step = rx
            .as_mut()
            .map(|r| *r.borrow_and_update())
            .unwrap_or(Decision {
                timeout,
                ..Default::default()
            });
        if let Some(reason) = step.end {
            return reason;
        }
        if paused.stopped != step.pause {
            #[cfg(unix)]
            paused.group.terminate(if step.pause {
                libc::SIGSTOP
            } else {
                libc::SIGCONT
            });
            paused.stopped = step.pause;
        }
        let deadline = async {
            if let Some(until) = step.timeout.and_then(|t| start.checked_add(t)) {
                tokio::time::sleep_until(until).await
            } else {
                std::future::pending::<()>().await
            }
        };
        if let Some(changes) = &mut rx {
            tokio::select! {
                _=deadline=>return "timeout",
                result=changes.changed()=>if result.is_err() {return "cancelled";}
            }
        } else {
            deadline.await;
            return "timeout";
        }
    }
}

pub async fn limit(o: &Options) -> Result<i32> {
    let Some(command) = &o.limit else {
        return Ok(0);
    };
    let text = command.to_string_lossy();
    let words = text.split_whitespace().collect::<Vec<_>>();
    let code = match words.as_slice() {
        ["mem", size] => {
            let threshold = crate::cli::size(size)? as u64;
            let free = tokio::task::block_in_place(limits::available_memory)?;
            if free < threshold / 2 {
                2
            } else {
                i32::from(free < threshold)
            }
        }
        ["load", load] => {
            let n = load.parse::<f64>()?;
            ensure!(n.is_finite(), "invalid --limit load");
            i32::from(!tokio::task::block_in_place(|| {
                limits::can_start(Some(n), None, false)
            })?)
        }
        ["io", value] => io::limit(value).await?,
        _ => {
            let cmd = crate::platform::shell_command(&o.template.shell, command);
            let status = tokio::process::Command::from(cmd)
                .env("SSHLOGIN", ":")
                .stdin(Stdio::null())
                .kill_on_drop(true)
                .status()
                .await
                .context("running --limit probe")?;
            status.code().unwrap_or(1)
        }
    };
    if matches!(o.debug.as_deref(), Some("limit" | "all")) {
        eprintln!("limit `{text}` result {code}");
    }
    Ok(code)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rotating_median_and_pressure() {
        let mut m = Median::default();
        for i in 0..999 {
            m.observe(Duration::from_secs(i));
        }
        assert_eq!(
            m.observe(Duration::from_secs(5000)),
            Duration::from_secs(499)
        );
        assert_eq!(active_count(99, 100), 1);
        assert_eq!(active_count(150, 100), 3);
        assert_eq!(active_count(200, 100), usize::MAX);
        let mut control = Control::default();
        let o = Options {
            memsuspend: Some(100),
            ..Default::default()
        };
        let readers = (1..=4)
            .map(|i| control.start(&o, i).unwrap())
            .collect::<Vec<_>>();
        control.update(1, Some("mem"));
        assert!(!readers[0].borrow().pause);
        assert!(readers[1].borrow().pause);
        assert_eq!(readers[3].borrow().end, Some("mem"));
        control.update(4, None);
        assert!(!readers[1].borrow().pause);
    }
}
