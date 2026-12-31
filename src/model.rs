use std::{
    collections::{BTreeMap, HashMap},
    ffi::OsString,
    path::PathBuf,
    sync::Arc,
    time::{Duration, SystemTime},
};

#[derive(Debug, Clone)]
pub struct Source {
    pub linked: bool,
    pub kind: SourceKind,
}
#[derive(Debug, Clone)]
pub enum SourceKind {
    Values(Vec<Vec<u8>>),
    File(PathBuf),
    Stdin,
}

#[derive(Clone, Debug, Default)]
pub struct InputOptions {
    pub sources: Vec<Source>,
    pub tmpdir: Option<PathBuf>,
    pub delimiter: Option<Vec<u8>>,
    pub link: bool,
    pub skip_empty: bool,
    pub skip_first_line: bool,
    pub eof: Option<Vec<u8>>,
    pub trim: Option<String>,
    pub max_args: Option<usize>,
    pub max_lines: Option<usize>,
    pub max_chars: Option<usize>,
    pub sizing_template: Option<Box<TemplateOptions>>,
    pub sizing_pools: BTreeMap<String, String>,
    pub sizing_shell_quote: usize,
    pub sizing_pipe: bool,
    pub xargs: bool,
    pub colsep: Option<String>,
    pub csv: bool,
    pub header: Option<String>,
    pub pipe: bool,
    pub pipepart: bool,
    pub block: usize,
    pub recstart: Vec<u8>,
    pub recend: Vec<u8>,
    pub remove_rec_sep: bool,
    pub round_robin: bool,
    pub regexp: bool,
    pub shuf: bool,
    pub jobs: usize,
    pub blocks_per_job: Option<usize>,
    pub group_by: Option<String>,
    pub bin: Option<String>,
    pub shard: Option<String>,
    pub block_timeout: Option<Duration>,
    pub milestone: Option<Vec<u8>>,
}

#[derive(Debug)]
pub struct Job {
    pub seq: usize,
    pub args: Vec<Vec<u8>>,
    pub headers: Arc<HashMap<String, usize>>,
    pub payload: Option<Payload>,
}
#[derive(Debug)]
pub enum Payload {
    Bytes(bytes::Bytes),
    File {
        path: PathBuf,
        offset: u64,
        len: u64,
    },
    Spool(std::fs::File),
}

#[derive(Debug, Clone, Default)]
pub struct TemplateOptions {
    pub command: Vec<OsString>,
    pub matches: Vec<crate::field_regex::FieldRegex>,
    pub shell: OsString,
    pub quote: bool,
    pub exec: bool,
    pub plus: bool,
    pub replace: Option<String>,
    pub seqreplace: Option<String>,
    pub slotreplace: Option<String>,
    pub replacements: BTreeMap<String, String>,
    pub context: bool,
    pub max_replace_args: Option<usize>,
    pub total_jobs: Option<usize>,
    pub jobs: usize,
}

#[derive(Debug, Clone, Default)]
pub struct LogOptions {
    pub joblog: Option<PathBuf>,
    pub jsonl: Option<PathBuf>,
    pub sqlite: Option<PathBuf>,
    pub resume: bool,
    pub resume_failed: bool,
    pub retry_failed: bool,
    pub verified: bool,
    pub dry_run: bool,
    pub template: Vec<u8>,
}
#[derive(Debug, Clone)]
pub struct Attempt {
    pub seq: usize,
    /// Stable across retries for {%} and all slot-based replacements.
    pub original_slot: usize,
    /// Current allocation used for resources, environment and logging.
    pub slot: usize,
    pub attempt: usize,
    pub command: Vec<u8>,
    pub start: SystemTime,
    pub runtime: Duration,
    pub send: u64,
    pub receive: u64,
    pub exit: i32,
    pub signal: i32,
    pub reason: Option<String>,
    pub resources: BTreeMap<String, String>,
    pub fingerprint: Option<String>,
    pub finished: bool,
}
