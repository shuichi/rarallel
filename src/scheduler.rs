use crate::{
    cli::{self, Mode, Options},
    executor::{self, Completed, Task},
    input,
    joblog::{self, Logger, Resume},
    model::*,
    os,
    output::{self, Budget},
    platform, results, template,
    ui::Ui,
};
use anyhow::{Context, Result, ensure};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    io::{self, IsTerminal, Write},
    sync::Arc,
    time::{Duration, SystemTime},
};
use tokio::{
    sync::{mpsc, oneshot},
    task::JoinSet,
    time::Instant,
};
use tokio_util::sync::CancellationToken;

type Work = (Job, Option<mpsc::Receiver<Payload>>);

fn producer(
    opts: InputOptions,
    retries: Option<Vec<(usize, Vec<u8>)>>,
    tee: bool,
    tee_spool: Option<std::sync::Weak<tempfile::NamedTempFile>>,
) -> Result<(mpsc::Receiver<Job>, oneshot::Receiver<Result<()>>)> {
    let (tx, rx) = mpsc::channel(2);
    let (done, res) = oneshot::channel();
    // Standard input can stay open indefinitely. This dedicated thread does not
    // keep the Tokio runtime alive when a halt condition closes the receiver.
    std::thread::Builder::new()
        .name("input".into())
        .spawn(move || {
            let outcome = if let Some(retries) = retries {
                for (seq, cmd) in retries {
                    if tx
                        .blocking_send(Job {
                            seq,
                            args: vec![cmd],
                            headers: Arc::default(),
                            payload: None,
                        })
                        .is_err()
                    {
                        break;
                    }
                }
                Ok(())
            } else if tee {
                crate::tee::produce(opts, tx, tee_spool)
            } else {
                input::produce(opts, tx)
            };
            let _ = done.send(outcome);
        })?;
    Ok((rx, res))
}

/// Streaming --round-robin workers each own one bounded input queue.
async fn dispatch(
    mut jobs: mpsc::Receiver<Job>,
    tx: mpsc::Sender<Work>,
    workers: usize,
    routed: bool,
) {
    let mut streams = Vec::new();
    let mut next = 0;
    while let Some(mut job) = jobs.recv().await {
        if workers == 0 {
            if tx.send((job, None)).await.is_err() {
                break;
            }
        } else if streams.len() < workers {
            let (send, rx) = mpsc::channel(1);
            streams.push(send);
            if tx.send((job, Some(rx))).await.is_err() {
                break;
            }
        } else {
            let Some(payload) = job.payload.take() else {
                break;
            };
            // A worker may deliberately stop reading (e.g. head). Preserve
            // every other stream's block assignment when this happens.
            if routed {
                next = job.seq - 1;
            }
            let _ = streams[next].send(payload).await;
            next = (next + 1) % workers;
        }
    }
}

struct Slots {
    busy: BTreeSet<usize>,
    pools: BTreeMap<String, VecDeque<String>>,
}
impl Slots {
    fn next(&self) -> usize {
        (1..).find(|i| !self.busy.contains(i)).unwrap()
    }
    fn claim(&mut self, a: &mut Attempt, routed: bool) {
        a.slot = if routed { a.seq } else { self.next() };
        if a.attempt == 1 {
            a.original_slot = a.slot;
        }
        self.busy.insert(a.slot);
        a.resources = self
            .pools
            .iter_mut()
            .map(|(name, values)| (name.clone(), values.pop_front().unwrap()))
            .collect()
    }
    fn release(&mut self, a: &Attempt) {
        self.busy.remove(&a.slot);
        for (name, value) in &a.resources {
            self.pools.get_mut(name).unwrap().push_back(value.clone())
        }
    }
}

struct Engine {
    o: Arc<Options>,
    budget: Budget,
    cancel: CancellationToken,
    running: JoinSet<Result<Completed>>,
    ready: VecDeque<Task>,
    ordered: BTreeMap<usize, Completed>,
    slots: Slots,
    issued: usize,
    emitted: usize,
    head: tokio::sync::watch::Sender<usize>,
    success: usize,
    failed: usize,
    status: Option<i32>,
    ui: Ui,
    resume: Resume,
    log: Logger,
    skip_results: bool,
    result_table: Option<results::TableWriter>,
    control: crate::control::Control,
}
impl Engine {
    fn enqueue(&mut self, (job, stream): Work) -> Result<()> {
        let o = &self.o;
        if !o.logs.retry_failed && template::skip(&o.template, &job) {
            return Ok(());
        }
        for predicate in &o.filters {
            if !predicate.matches(o, &job, self.slots.next())? {
                return Ok(());
            }
        }
        let fingerprint = (!o.logs.retry_failed && !o.logs.template.is_empty()).then(|| {
            let mut hash = blake3::Hasher::new();
            for field in std::iter::once(&o.logs.template).chain(&job.args) {
                hash.update(&(field.len() as u64).to_le_bytes());
                hash.update(field);
            }
            let headers = job.headers.iter().collect::<BTreeMap<_, _>>();
            hash.update(&(headers.len() as u64).to_le_bytes());
            for (name, pos) in headers {
                hash.update(&(name.len() as u64).to_le_bytes());
                hash.update(name.as_bytes());
                hash.update(&(*pos as u64).to_le_bytes());
            }
            hash.finalize().to_string()
        });
        if self.resume.skip(job.seq, fingerprint.as_deref())? {
            return Ok(());
        }
        if self.skip_results
            && let Some(name) = &o.results
            && !results::is_table(name)
        {
            let expanded =
                template::expand(&o.template, &job, self.slots.next(), &BTreeMap::new(), name)?;
            let layout = results::Layout::for_job(o, &expanded != name, None);
            if results::completed(&expanded, layout, &job) {
                return Ok(());
            }
        }
        let command = if o.logs.retry_failed {
            job.args[0].clone()
        } else {
            vec![]
        };
        let argv = if o.logs.retry_failed {
            vec![os(&command)]
        } else {
            vec![]
        };
        let attempt = Attempt {
            seq: job.seq,
            original_slot: 0,
            slot: 0,
            attempt: 1,
            command,
            start: SystemTime::now(),
            runtime: Duration::ZERO,
            send: 0,
            receive: 0,
            exit: 0,
            signal: 0,
            reason: None,
            resources: BTreeMap::new(),
            fingerprint,
            finished: true,
        };
        self.ready.push_back(Task {
            index: self.issued,
            temp: None,
            job,
            attempt,
            argv,
            stream,
        });
        self.issued += 1;
        Ok(())
    }
    fn launch(&mut self) -> Result<()> {
        let mut task = self.ready.pop_front().unwrap();
        self.slots.claim(
            &mut task.attempt,
            self.o.input.bin.is_some() || self.o.input.shard.is_some(),
        );
        let program_len = task.prepare(&self.o)?;
        let a = &task.attempt;
        let show_command = self.o.trace || self.o.verbose && !self.o.logs.dry_run;
        let debug = matches!(self.o.debug.as_deref(), Some("all" | "run"));
        self.ui
            .before_output(self.o.terminal.interactive || show_command || debug);
        if self.o.terminal.interactive
            && !tokio::task::block_in_place(|| crate::terminal::confirm(&a.command))?
        {
            task.attempt.exit = -2;
            task.attempt.reason = Some("skipped".into());
            task.attempt.finished = true;
            return self.complete(Completed {
                task,
                stdout: output::Capture::bytes(vec![]),
                stderr: output::Capture::bytes(vec![]),
            });
        }
        if show_command {
            let mut line = a.command.clone();
            line.push(b'\n');
            if self.o.trace {
                io::stderr().write_all(&line)?
            } else {
                io::stdout().write_all(&line)?
            }
        }
        if debug {
            eprintln!(
                "{} processes . Starting ({}): {}",
                self.running.len(),
                a.seq,
                String::from_utf8_lossy(&a.command)
            );
        }
        self.ui.start(
            a.seq,
            a.slot,
            &a.command,
            program_len,
            &task.job.args,
            &a.resources,
        );
        let control = self.control.start(&self.o, a.seq);
        self.running.spawn(executor::run(
            task,
            self.o.clone(),
            self.budget.clone(),
            self.cancel.clone(),
            self.head.subscribe(),
            control,
        ));
        Ok(())
    }
    fn record(&mut self, item: Completed) -> Result<()> {
        let Completed {
            task,
            stdout,
            stderr,
        } = item;
        let prints = match &self.o.results {
            Some(name) if !self.o.logs.dry_run => results::stdout_table(name) || self.skip_results,
            _ => stdout.size > 0 || stderr.size > 0 || self.o.files.is_some(),
        };
        self.ui.before_output(prints || self.log.writes_stdout());
        tokio::task::block_in_place(|| {
            let last = output::end(
                &self.o,
                &task.job,
                &task.attempt,
                stdout,
                stderr,
                self.result_table.as_mut(),
            )?;
            self.ui.after_output(last)?;
            self.log.record(&task.attempt)
        })?;
        self.emitted += 1;
        if self.o.keep && self.o.mode == Mode::Lines {
            self.head.send_replace(self.emitted);
        }
        Ok(())
    }
    fn complete(&mut self, mut item: Completed) -> Result<()> {
        drop(item.task.stream.take());
        let a = &mut item.task.attempt;
        self.slots.release(a);
        self.control.finish(&self.o, a.seq, a.runtime);
        if self.status.is_some() {
            a.finished = true
        }
        if a.reason.as_deref() == Some("timeout") {
            self.ui.clear();
            let mut err = io::stderr().lock();
            writeln!(
                err,
                "parallel: Warning: This job was killed because it timed out:"
            )?;
            err.write_all(b"parallel: Warning: ")?;
            err.write_all(&a.command)?;
            err.write_all(b"\n")?;
        }
        self.ui.done(a, &item.stderr.tail);
        if !a.finished {
            if self.log.writes_stdout() {
                self.ui.clear();
            }
            self.log.record(a)?;
            a.attempt += 1;
            self.ready.push_front(item.task);
            return Ok(());
        }
        if self.o.fast {
            // GNU's per-command fast log has no transfer counters.
            a.receive = 0;
            a.send = 0;
            if self.o.propagate {
                self.failed += if crate::fast::batched(&self.o) {
                    a.exit.clamp(0, 101) as usize
                } else {
                    usize::from(a.reason.is_some())
                };
            }
        } else if a.reason.is_some() {
            self.failed += 1
        } else {
            self.success += 1
        }
        // GNU publishes a completed job's grouped stderr before the halt
        // diagnostic. Decide cancellation immediately, defer only the text.
        let mut diagnostic = Vec::new();
        if self.status.is_none()
            && let Some(h) = self.o.halt
        {
            if h.done || h.success == a.reason.is_none() {
                self.ui.clear();
                let what = if h.done {
                    "finished"
                } else if h.success {
                    "succeeded"
                } else {
                    "failed"
                };
                writeln!(diagnostic, "parallel: This job {what}:")?;
                diagnostic.extend_from_slice(&a.command);
                diagnostic.push(b'\n');
            }
            let count = if h.done {
                self.success + self.failed
            } else if h.success {
                self.success
            } else {
                self.failed
            };
            let threshold = if h.pct {
                self.o
                    .template
                    .total_jobs
                    .unwrap_or(self.issued)
                    .saturating_mul(h.threshold)
                    .div_ceil(100)
            } else {
                h.threshold
            };
            if count >= threshold.max(1) {
                self.status = Some(if h.success {
                    0
                } else if h.pct
                    && self
                        .o
                        .template
                        .total_jobs
                        .unwrap_or(self.issued)
                        .saturating_mul(h.threshold)
                        != 100
                {
                    (self.failed * 100)
                        .div_ceil(self.o.template.total_jobs.unwrap_or(self.issued).max(1))
                        as i32
                } else if threshold == 1 {
                    if a.exit != 0 || a.signal == 0 {
                        a.exit
                    } else {
                        (128 + a.signal).max(1)
                    }
                } else if h.done && self.failed == 0 {
                    // 20261222: when done=N (N>1) triggers without a failure
                    // the unset failure counter leaves the cap as the result.
                    101
                } else {
                    self.failed.min(101) as i32
                });
                if h.now {
                    self.cancel.cancel()
                } else if !self.running.is_empty() {
                    writeln!(
                        diagnostic,
                        "parallel: Starting no more jobs. Waiting for {} jobs to finish.",
                        self.running.len()
                    )?;
                }
            }
        }
        if self.o.keep {
            self.ordered.insert(item.task.index, item);
            while let Some(next) = self.ordered.remove(&self.emitted) {
                self.record(next)?
            }
        } else {
            self.record(item)?
        }
        if !diagnostic.is_empty() {
            io::stderr().lock().write_all(&diagnostic)?;
        }
        Ok(())
    }
    async fn drive(
        &mut self,
        mut rx: mpsc::Receiver<Work>,
        done: oneshot::Receiver<Result<()>>,
    ) -> Result<i32> {
        let mut tick = tokio::time::interval(Duration::from_millis(150));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut delay = Instant::now();
        let mut jobs = self.o.jobs;
        let mut max_load = self.o.max_load;
        let mut job_cap = jobs;
        let mut adaptive = jobs as f64;
        let mut decrease = 0.3f64.powf(1. / adaptive.max(1.));
        let mut eof = false;
        let mut barrier = false;
        let interrupt = platform::interrupt();
        tokio::pin!(interrupt);
        loop {
            if self.status.is_some() {
                rx.close();
                self.control.resume_all();
                self.ready.clear();
                if self.running.is_empty() {
                    break;
                }
            }
            if eof && self.running.is_empty() && self.ready.is_empty() {
                break;
            }
            let capacity = self.running.len() < jobs && self.status.is_none();
            if capacity && !self.ready.is_empty() && Instant::now() >= delay {
                let can_start = if max_load.is_none()
                    && self.o.memfree.is_none()
                    && self.o.memsuspend.is_none()
                    && !self.o.noswap
                {
                    true
                } else {
                    tokio::task::block_in_place(|| {
                        let required = self
                            .o
                            .memfree
                            .unwrap_or(0)
                            .saturating_add(self.o.memsuspend.unwrap_or(0));
                        crate::limits::can_start(
                            max_load,
                            (required > 0).then_some(required),
                            self.o.noswap,
                        )
                    })?
                };
                let limit = if self.o.limit.is_some() {
                    tokio::select! {
                        signal=&mut interrupt=>{self.status=Some(signal?);self.cancel.cancel();continue;},
                        code=crate::control::limit(&self.o)=>code?,
                    }
                } else {
                    0
                };
                if can_start && limit == 0 {
                    self.launch()?;
                    delay = Instant::now() + self.o.delay;
                } else {
                    delay = Instant::now() + Duration::from_millis(150)
                }
                continue;
            }
            // Bound both in-flight work and completed output waiting behind -k.
            if barrier && self.running.is_empty() && self.ready.is_empty() {
                barrier = false;
            }
            let accept = capacity
                && self.ready.is_empty()
                && !eof
                && !barrier
                && self.ordered.len() < jobs.max(2);
            // Restore the TUI once after a batch of grouped output, without
            // leaving the terminal blank until the next timer tick.
            self.ui.resume();
            tokio::select! {
                signal=&mut interrupt,if !self.cancel.is_cancelled()=>{
                    self.status=Some(signal?);self.cancel.cancel();
                }
                _=tick.tick()=>{
                    self.ui.tick();
                    if self.status.is_none() && !self.running.is_empty() {
                        let limit=if self.o.limit.is_some() {
                            tokio::select!{
                                signal=&mut interrupt=>{self.status=Some(signal?);self.cancel.cancel();continue;},
                                code=crate::control::limit(&self.o)=>code?,
                            }
                        } else {0};
                        self.control.pressure(&self.o,limit)?;
                    }
                    if let Some(path)=&self.o.load_file
                        && let Ok(s)=tokio::fs::read_to_string(path).await
                        && let Ok(value)=cli::load_limit(s.trim(), self.o.cpus) {
                        max_load=Some(value);
                    }
                    if let Some(path)=&self.o.jobs_file
                        &&let Ok(s)=tokio::fs::read_to_string(path).await
                        &&let Ok((n, _))=cli::jobs_spec(&s, self.o.cpus) {
                        // A poll of an unchanged file must not undo backoff.
                        // Empty or incomplete rewrites keep the last valid cap.
                        let next = n.min(self.o.pools.values().map(Vec::len).min().unwrap_or(usize::MAX));
                        if next != job_cap {
                            job_cap = next;
                            jobs = next;
                            adaptive = next as f64;
                            decrease = 0.3f64.powf(1. / adaptive);
                        }
                    }
                }
                _=tokio::time::sleep_until(delay),if capacity&&!self.ready.is_empty()=>{}
                item=rx.recv(),if accept=>match item{
                    Some((job, _)) if job.seq == 0 => barrier = true,
                    Some(job) => self.enqueue(job)?,
                    None => eof=true
                },
                Some(result)=self.running.join_next(),if !self.running.is_empty()=>{
                    let item = result??;
                    if self.o.auto_jobs {
                        // Keep the fractional target across completions. Concurrency
                        // recovers five times more slowly than it decreases.
                        let scale = if item.task.attempt.exit != 0 {decrease} else {decrease.powf(-0.2)};
                        adaptive = (adaptive*scale).clamp(1., job_cap as f64);
                        jobs=adaptive.ceil() as usize;
                        if matches!(self.o.debug.as_deref(),Some("autojobs"|"all")) {
                            self.ui.clear();
                            eprintln!("max jobs {adaptive}");
                        }
                    }
                    self.complete(item)?;
                },
            }
        }
        while let Some((_, item)) = self.ordered.pop_first() {
            self.record(item)?
        }
        if self.status.is_none() {
            done.await.context("input thread stopped")??
        }
        let normal = if self.o.halt.is_some_and(|h| h.pct) {
            (self.failed * 100).div_ceil((self.success + self.failed).max(1))
        } else {
            self.failed.min(101)
        };
        Ok(self.status.unwrap_or(normal as i32))
    }
}

pub async fn run(mut o: Options) -> Result<i32> {
    if matches!(o.debug.as_deref(), Some("init" | "all")) {
        eprintln!("Global::shell {}", o.template.shell.to_string_lossy());
    }
    o.logs.sqlite = o
        .logs
        .sqlite
        .as_deref()
        .map(joblog::sqlite_path)
        .transpose()?;
    results::validate(&o)?;
    let uses_total = template::needs_total(&o)?;
    let skip_results = o.results.is_some() && o.logs.resume;
    let results_only = o.results.is_some()
        && o.logs.joblog.is_none()
        && o.logs.jsonl.is_none()
        && o.logs.sqlite.is_none();
    if results_only {
        // Directory results can stand in for --resume, but lack exit status.
        o.logs.resume = false;
        o.logs.resume_failed = false;
    }
    let (mut resume, log) = joblog::open(&o.logs)?;
    let result_table =
        results::TableWriter::open(o.results.as_deref(), skip_results && results_only)?;
    let retries = resume.retries();
    if let Some(list) = &retries {
        o.template.total_jobs = Some(list.len())
    }
    let live_tee = o.tee && retries.is_none() && crate::tee::live(&o);
    let mut input = o.input.clone();
    if o.tee && input.pipe {
        // The header belongs to the broadcast data, not to the ::: list.
        input.header = None;
    }
    if live_tee {
        input.pipe = false;
    }
    // Keep ownership of the spool here. The input thread may still be blocked
    // on stdin when the scheduler exits on a signal.
    let tee_spool = (o.tee && !live_tee && !o.input.pipepart && retries.is_none())
        .then(|| tempfile::NamedTempFile::new_in(&o.tmpdir).map(Arc::new))
        .transpose()
        .context("creating --tee spool")?;
    let (rx, done) = producer(
        input,
        retries,
        o.tee && !live_tee,
        tee_spool.as_ref().map(Arc::downgrade),
    )?;
    let (tx, work) = mpsc::channel(1);
    let need_count = o.template.total_jobs.is_none()
        && ((o.tui
            && io::stdout().is_terminal()
            && io::stderr().is_terminal()
            && !o.input.pipe
            && !o.input.pipepart
            && o.input
                .sources
                .iter()
                .all(|s| matches!(s.kind, SourceKind::Values(_))))
            || o.halt.is_some_and(|h| h.pct)
            || matches!(o.progress.as_deref(), Some("bar" | "eta"))
            || uses_total);
    let (rx, done) = if need_count {
        ensure!(
            live_tee || !o.input.pipe && !o.input.pipepart,
            "set --total-jobs for this streaming progress or halt mode"
        );
        let (replay, replayed) = mpsc::channel(2);
        let (total, count) = oneshot::channel();
        let (finish, mut replay_result) = oneshot::channel();
        let tmpdir = o.input.tmpdir.clone();
        std::thread::Builder::new()
            .name("count".into())
            .spawn(move || {
                let _ = finish.send(input::count_jobs(rx, replay, total, tmpdir.as_deref()));
            })?;
        o.template.total_jobs = Some(tokio::select! {
            signal=platform::interrupt()=>return Ok(signal?),
            count=count=>match count{Ok(n)=>n,Err(e)=>{(&mut replay_result).await??;return Err(e.into())}}
        });
        done.await??;
        (replayed, replay_result)
    } else {
        (rx, done)
    };
    // Only total-dependent replacements change the meaning of earlier jobs
    // when more input is appended. Keep other fingerprints stable.
    if uses_total && !o.logs.template.is_empty() {
        let total = o.template.total_jobs.context("missing job count")?;
        o.logs.template.extend_from_slice(b"\0total\0");
        o.logs
            .template
            .extend_from_slice(&(total as u64).to_le_bytes());
    }
    let (rx, done) = if crate::fast::batched(&o) {
        crate::fast::batches(&o, (rx, done))
    } else {
        (rx, done)
    };
    let routed = o.input.bin.is_some() || o.input.shard.is_some();
    let done = if live_tee {
        let (finish, result) = oneshot::channel();
        tokio::spawn(async move {
            let sent = crate::tee::broadcast(rx, tx).await;
            let read = done.await.context("tee input stopped").and_then(|r| r);
            let _ = finish.send(sent.and(read));
        });
        result
    } else {
        tokio::spawn(dispatch(
            rx,
            tx,
            if o.input.round_robin || routed {
                o.jobs
            } else {
                0
            },
            routed,
        ));
        done
    };
    let ui = Ui::new(
        o.tui && o.mode == Mode::Group,
        o.summary,
        o.progress.as_deref(),
        o.template.total_jobs,
        o.jobs,
    );
    let pools = o
        .pools
        .iter()
        .map(|(k, v)| (k.clone(), v.clone().into()))
        .collect();
    // All children need distinct, initially nonexistent PARALLEL_TMP paths.
    // Create one private namespace for the run so clean-up never touches an
    // unrelated file, even if the job creates a directory at its own path.
    if !o.logs.dry_run && !o.cat && !o.fifo {
        let path = o.tmpdir.canonicalize().context("resolving --tmpdir")?;
        o.scratch = Some(tempfile::Builder::new().prefix("par").tempdir_in(path)?);
    }
    let mut engine = Engine {
        budget: Budget::new(o.memory_limit),
        o: Arc::new(o),
        cancel: CancellationToken::new(),
        running: JoinSet::new(),
        ready: VecDeque::new(),
        ordered: BTreeMap::new(),
        slots: Slots {
            busy: BTreeSet::new(),
            pools,
        },
        issued: 0,
        emitted: 0,
        head: tokio::sync::watch::channel(0).0,
        success: 0,
        failed: 0,
        status: None,
        ui,
        resume,
        log,
        skip_results,
        result_table,
        control: Default::default(),
    };
    let outcome = engine.drive(work, done).await;
    engine.cancel.cancel();
    while engine.running.join_next().await.is_some() {}
    engine.ui.finish();
    engine.log.finish()?;
    outcome
}
