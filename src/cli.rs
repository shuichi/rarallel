use crate::{
    compat::{self, Action, Diagnostic},
    model::*,
    os, raw,
};
use anyhow::{Context, Result, bail, ensure};
use std::{
    collections::{BTreeMap, VecDeque},
    env,
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
    time::Duration,
};

const GNU: &str = include_str!("gnu-options.txt");
const EXTRA: &str = "pool=s\njoblog-jsonl=s\njoblog-sqlite=s\nresume-verified\nexec\ncheck\nsummary\ntui\nshell=s\nshuffle\nbuffer-limit=s\nmemory-limit=s";
pub const HELP: &str = include_str!("help.txt");
const VERSION: &str = concat!(
    "rarallel ",
    env!("CARGO_PKG_VERSION"),
    "\n © 2027 Shuichi Kurabayashi",
    "\n License GPLv3+: GNU GPL version 3 or later https://gnu.org/licenses/gpl.html",
    "\n Web site: https://shuichi.github.io/rarallel/",
);

#[derive(Default, Clone, Copy, Debug, PartialEq)]
pub enum Mode {
    #[default]
    Group,
    Ungroup,
    Lines,
}
#[derive(Clone, Copy, Debug)]
pub struct Halt {
    pub now: bool,
    pub success: bool,
    pub done: bool,
    pub threshold: usize,
    pub pct: bool,
}
impl Halt {
    fn parse(s: &str) -> Result<Option<Self>> {
        let s = match s {
            "never" | "0" => return Ok(None),
            "1" => "soon,fail=1",
            "2" => "now,fail=1",
            "-1" => "soon,success=1",
            "-2" => "now,success=1",
            _ => s,
        };
        let (when, condition) = s.split_once(',').unwrap_or(("soon", s));
        let (target, n) = condition
            .split_once('=')
            .context("expected --halt soon,fail=N or now,success=N")?;
        let pct = n.ends_with('%');
        let threshold = n.trim_end_matches('%').parse()?;
        ensure!(
            matches!(when, "soon" | "now")
                && matches!(target, "success" | "fail" | "done")
                && threshold > 0
                && (!pct || threshold <= 100),
            "invalid --halt {s}"
        );
        Ok(Some(Self {
            now: when == "now",
            success: target == "success",
            done: target == "done",
            threshold,
            pct,
        }))
    }
}

#[derive(Default, Debug)]
pub struct Options {
    pub input: InputOptions,
    pub template: TemplateOptions,
    pub logs: LogOptions,
    pub jobs: usize,
    pub cpus: usize,
    pub max_load: Option<f64>,
    pub load_file: Option<PathBuf>,
    pub memfree: Option<u64>,
    pub noswap: bool,
    pub jobs_file: Option<PathBuf>,
    pub auto_jobs: bool,
    pub retry_expression: Option<OsString>,
    pub scratch: Option<tempfile::TempDir>,
    pub keep: bool,
    pub mode: Mode,
    pub tag: Option<OsString>,
    pub color: bool,
    pub color_failed: bool,
    pub latest_line: bool,
    pub compress: bool,
    pub compress_program: Option<OsString>,
    pub decompress_program: Option<OsString>,
    pub verbose: bool,
    pub trace: bool,
    pub check: bool,
    pub results: Option<OsString>,
    pub tmpdir: PathBuf,
    pub workdir: Option<OsString>,
    pub slot_var: Option<OsString>,
    pub halt: Option<Halt>,
    pub delay: Duration,
    pub timeout: Option<Duration>,
    pub retries: usize,
    pub buffer_limit: usize,
    pub memory_limit: usize,
    pub pools: BTreeMap<String, Vec<String>>,
    pub summary: bool,
    pub tui: bool,
    pub progress: Option<String>,
    pub info: Option<String>,
    pub action: Option<Action>,
    pub show_limits: bool,
    pub debug: Option<String>,
    pub memsuspend: Option<u64>,
    pub limit: Option<OsString>,
    pub timeout_factor: Option<f64>,
    pub filters: Vec<crate::predicate::Predicate>,
    pub templates: Vec<(OsString, OsString)>,
    pub template_sources: Vec<PathBuf>,
    pub(crate) active_outputs: std::sync::Mutex<std::collections::HashSet<PathBuf>>,
    pub cleanup: bool,
    pub fast: bool,
    pub propagate: bool,
    pub nice: Option<i32>,
    pub files: Option<u8>,
    pub cat: bool,
    pub fifo: bool,
    pub tee: bool,
    pub shell_quote: usize,
    pub terminal: crate::terminal::Settings,
    pub semaphore: crate::semaphore::Settings,
    pub term_seq: Vec<(i32, Duration)>,
}

type Flag = (&'static str, OsString);
fn spec(name: &str) -> Result<(&'static str, Option<char>)> {
    let mut prefix = None;
    let mut ambiguous = false;
    for (s, gnu) in GNU
        .lines()
        .map(|s| (s, true))
        .chain(EXTRA.lines().map(|s| (s, false)))
    {
        let key = s.split(['=', ':']).next().unwrap();
        let option = (
            key.split('|').next().unwrap(),
            s[key.len()..].chars().next(),
        );
        for alias in key.split('|') {
            if alias == name {
                return Ok(option);
            }
            // GNU abbreviations refer to one option, possibly via multiple
            // aliases. Never abbreviate an extension or a short flag.
            if gnu && name.len() > 1 && !key.starts_with('_') && alias.starts_with(name) {
                if prefix.is_some_and(|previous| previous != option) {
                    ambiguous = true;
                }
                prefix = Some(option);
            }
        }
    }
    if !ambiguous && let Some(option) = prefix {
        return Ok(option);
    }
    bail!("unknown option '{name}'")
}

fn tokenize(args: Vec<OsString>) -> Result<(Vec<Flag>, Vec<OsString>)> {
    let mut args = VecDeque::from(args);
    let mut flags = Vec::new();
    while let Some(arg) = args.pop_front() {
        let bytes = raw(&arg);
        if bytes == b"--" {
            break;
        }
        if bytes == b"-" || !bytes.starts_with(b"-") {
            args.push_front(arg);
            break;
        }
        let long = bytes.starts_with(b"--");
        let mut rest = &bytes[if long { 2 } else { 1 }..];
        while !rest.is_empty() {
            let n = if long {
                memchr::memchr(b'=', rest).unwrap_or(rest.len())
            } else {
                1
            };
            let raw_name = std::str::from_utf8(&rest[..n])?;
            let lowercase;
            let name =
                if long && raw_name.len() > 1 && raw_name.bytes().any(|b| b.is_ascii_uppercase()) {
                    lowercase = raw_name.to_ascii_lowercase();
                    lowercase.as_str()
                } else {
                    raw_name
                };
            let (key, takes) = spec(name)?;
            rest = &rest[n..];
            let value = if let Some(kind) = takes {
                if !rest.is_empty() {
                    let v = if long { &rest[1..] } else { rest };
                    rest = &[];
                    os(v)
                } else if kind == ':'
                    && args.front().is_none_or(|v| {
                        v.to_string_lossy().starts_with('-')
                            || (key == "max-lines" && v.to_string_lossy().parse::<usize>().is_err())
                    })
                {
                    OsString::new()
                } else {
                    args.pop_front()
                        .with_context(|| format!("missing value for {name}"))?
                }
            } else {
                ensure!(!long || rest.is_empty(), "{name} does not accept a value");
                OsString::new()
            };
            flags.push((key, value));
        }
    }
    Ok((flags, args.into()))
}

pub(crate) fn bundle_args(args: Vec<OsString>) -> Result<(Vec<OsString>, Vec<OsString>)> {
    let (flags, command) = tokenize(args)?;
    let mut opts = vec![];
    for (name, value) in flags {
        if name == "combineexec" {
            continue;
        }
        let mut arg = OsString::from(format!("--{name}"));
        if spec(name)?.1.is_some() {
            arg.push("=");
            arg.push(value);
        }
        opts.push(arg);
    }
    Ok((opts, command))
}

// On Unix the kernel may deliver the entire shebang tail as a single word.
// Split it as arguments, without evaluating shell substitutions.
fn shebang(mut args: Vec<OsString>) -> Result<Vec<OsString>> {
    let Some(text) = args.first().and_then(|w| w.to_str()) else {
        return Ok(args);
    };
    let Some(tail) = ["--shebang", "--hashbang"].into_iter().find_map(|prefix| {
        text.strip_prefix(prefix)
            .filter(|s| s.is_empty() || s.starts_with(char::is_whitespace))
    }) else {
        return Ok(args);
    };
    let words = shell_words::split(tail.trim_end_matches('\r'))?;
    ensure!(args.len() > 1, "--shebang requires a script");
    let script = args.pop().unwrap();
    let mut out = vec!["--skip-first-line".into(), "-a".into(), script];
    out.extend(words.into_iter().map(OsString::from));
    out.extend(args.into_iter().skip(1));
    Ok(out)
}

fn config(flags: &[Flag]) -> Result<Vec<OsString>> {
    if flags.iter().any(|f| f.0 == "plain") {
        return Ok(vec![]);
    }
    let home = env::home_dir();
    let mut dirs = Vec::new();
    if let Some(x) = env::var_os("PARALLEL_HOME").filter(|p| !p.is_empty()) {
        dirs.push(x.into())
    }
    if let Some(x) = env::var_os("XDG_CONFIG_HOME")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .or_else(|| home.as_ref().map(|h| h.join(".config")))
    {
        dirs.push(x.join("parallel"))
    }
    if let Some(x) = env::var_os("XDG_CONFIG_DIRS") {
        dirs.extend(
            env::split_paths(&x)
                .filter(|p| !p.as_os_str().is_empty())
                .map(|p| p.join("parallel")),
        )
    }
    if let Some(h) = &home {
        dirs.push(h.join(".parallel"))
    }
    let mut files = vec![];
    if flags.iter().any(|f| f.0 == "profile") {
        for (_, file) in flags.iter().filter(|f| f.0 == "profile") {
            if Path::new(file).components().count() > 1 {
                files.push(file.into())
            } else {
                files.extend(dirs.iter().map(|d| d.join(file)).filter(|p| p.is_file()))
            }
        }
    } else {
        #[cfg(unix)]
        files.push("/etc/parallel/config".into());
        files.extend(dirs.iter().map(|d| d.join("config")));
        if let Some(h) = home {
            files.push(h.join(".parallelrc"))
        }
    }
    let mut words = Vec::new();
    for file in files {
        if !file.is_file() {
            continue;
        }
        let src = std::fs::read_to_string(&file).with_context(|| file.display().to_string())?;
        for line in src.lines().filter(|s| !s.trim_start().starts_with('#')) {
            words.extend(shell_words::split(line)?.into_iter().map(OsString::from))
        }
    }
    if let Ok(parallel) = env::var("PARALLEL") {
        words.extend(
            shell_words::split(&parallel)?
                .into_iter()
                .map(OsString::from),
        )
    }
    Ok(words)
}

pub fn concurrency(s: &str, cpus: usize) -> Result<usize> {
    // Unlimited concurrency remains bounded by the process descriptor budget.
    if s == "0" {
        return Ok(job_limit());
    }
    Ok((load_limit(s, cpus)?.ceil() as usize).clamp(1, job_limit()))
}

// Keep initial parsing and subsequent reads of a --jobs file in sync.
// The scheduling mode is selected at startup; rereads change the cap.
pub(crate) fn jobs_spec(s: &str, cpus: usize) -> Result<(usize, bool)> {
    let spec = s.trim();
    let auto = spec.strip_suffix("auto");
    let count = match auto {
        Some("") => "1",
        Some(n) => n,
        None => spec,
    };
    Ok((concurrency(count, cpus)?, auto.is_some()))
}

pub(crate) fn load_limit(s: &str, cpus: usize) -> Result<f64> {
    let number = s.strip_suffix('%').unwrap_or(s);
    ensure!(
        number
            .bytes()
            .all(|c| c.is_ascii_digit() || matches!(c, b'.' | b'+' | b'-')),
        "invalid limit"
    );
    let mut value = number.parse::<f64>()?;
    if s.ends_with('%') {
        value *= cpus as f64 / 100.;
    }
    if number.starts_with(['+', '-']) {
        value += cpus as f64;
    }
    ensure!(value.is_finite(), "invalid limit");
    Ok(value.max(0.01))
}
fn job_limit() -> usize {
    #[cfg(unix)]
    {
        // SAFETY: sysconf takes a constant and no pointers.
        let max = unsafe { libc::sysconf(libc::_SC_OPEN_MAX) };
        if max > 0 {
            return ((max as usize).saturating_sub(32) / 6).clamp(1, 4096);
        }
    }
    512
}
fn duration(s: &str) -> Result<Duration> {
    let normalized = s.to_ascii_lowercase();
    let mut rest = normalized.as_str();
    let mut total = 0.;
    ensure!(!s.is_empty(), "missing duration");
    while !rest.is_empty() {
        let end = rest
            .find(|c: char| !c.is_ascii_digit() && c != '.')
            .unwrap_or(rest.len());
        let n: f64 = rest[..end]
            .parse()
            .context("expected a time in seconds, e.g. 0.5 or 1m30s")?;
        rest = &rest[end..];
        let (mult, used) = match rest.as_bytes().first() {
            None => (1., 0),
            Some(b'm') if rest.starts_with("ms") => (0.001, 2),
            Some(b's') => (1., 1),
            Some(b'm') => (60., 1),
            Some(b'h') => (3600., 1),
            Some(b'd') => (86400., 1),
            _ => bail!("unsupported duration '{s}'"),
        };
        total += n * mult;
        rest = &rest[used..];
    }
    Ok(Duration::try_from_secs_f64(total)?)
}

fn semaphore_timeout(s: &str) -> Result<f64> {
    if let Ok(seconds) = s.parse::<f64>() {
        ensure!(seconds.is_finite(), "invalid semaphore timeout");
        return Ok(seconds);
    }
    let seconds = duration(s.strip_prefix(['-', '+']).unwrap_or(s))?.as_secs_f64();
    Ok(if s.starts_with('-') {
        -seconds
    } else {
        seconds
    })
}

fn timeout(s: &str) -> Result<(Option<Duration>, Option<f64>)> {
    static VALID: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"^(?:[0-9]+(?:\.[0-9]+)?%?|(?:[0-9]+(?:\.[0-9]+)?[dhmsDHMS])+)$")
            .unwrap()
    });
    let error = || Diagnostic("--timeout must be seconds or percentage.".into());
    if !VALID.is_match(s) {
        return Err(error().into());
    }
    if let Some(p) = s.strip_suffix('%') {
        let factor = p.parse::<f64>()? / 100.;
        if !factor.is_finite() {
            return Err(error().into());
        }
        Ok((None, (factor > 0.).then_some(factor)))
    } else {
        let value = duration(s).map_err(|_| error())?;
        Ok(((!value.is_zero()).then_some(value), None))
    }
}
pub(crate) fn size(s: &str) -> Result<usize> {
    // GNU interprets bare uppercase prefixes as powers of 1024.
    parse_size(s, s.ends_with(['K', 'M', 'G', 'T']))
}

fn parse_size(s: &str, binary: bool) -> Result<usize> {
    let end = s
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(s.len());
    let unit = s[end..].trim_end_matches(['B', 'b']).to_ascii_lowercase();
    let power = match unit.trim_end_matches('i') {
        "" => 0,
        "k" => 1,
        "m" => 2,
        "g" => 3,
        "t" => 4,
        _ => bail!("unsupported size '{s}'"),
    };
    let base: f64 = if binary || unit.ends_with('i') {
        1024.
    } else {
        1000.
    };
    let n = s[..end].parse::<f64>()? * base.powi(power);
    ensure!(n >= 1. && n < usize::MAX as f64, "invalid size {s}");
    Ok(n as usize)
}
// GNU decodes tag escapes in stages. In particular, an octal escape
// always consumes three digits or one, never two. Keep bytes intact on Unix.
fn unquote_tag(value: OsString) -> OsString {
    if !value.as_encoded_bytes().contains(&b'\\') {
        return value;
    }
    use regex::bytes::{Captures, Regex};
    let mut bytes = raw(&value);
    for pattern in [r"\\(?:[nrt]|x[0-9a-fA-F]{1,2})", r"\\[0-7]{3}", r"\\[0-9]"] {
        let escapes = Regex::new(pattern).unwrap();
        if let std::borrow::Cow::Owned(result) =
            escapes.replace_all(&bytes, |m: &Captures<'_>| match &m[0][1..] {
                b"t" => vec![b'\t'],
                b"n" => vec![b'\n'],
                b"r" => vec![b'\r'],
                [b'x', hex @ ..] => {
                    vec![u8::from_str_radix(std::str::from_utf8(hex).unwrap(), 16).unwrap()]
                }
                [d @ (b'8' | b'9')] => vec![*d],
                octal => {
                    let n = octal.iter().fold(0u16, |n, &d| n * 8 + u16::from(d - b'0'));
                    match u8::try_from(n) {
                        Ok(byte) => vec![byte],
                        Err(_) => char::from_u32(n.into()).unwrap().to_string().into_bytes(),
                    }
                }
            })
        {
            bytes = result;
        }
    }
    os(&bytes)
}

pub(crate) fn retry_count(text: &str) -> Result<usize> {
    Ok(match text.trim_ascii().parse()? {
        0 => usize::MAX,
        n => n,
    })
}

fn unescape(s: &OsStr) -> Result<Vec<u8>> {
    let b = raw(s);
    let mut out = vec![];
    let mut it = b.into_iter().peekable();
    while let Some(c) = it.next() {
        if c != b'\\' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some(b'n') => out.push(b'\n'),
            Some(b'r') => out.push(b'\r'),
            Some(b't') => out.push(b'\t'),
            Some(b'\\') | None => out.push(b'\\'),
            Some(b'x') => {
                let x = it.by_ref().take(2).collect::<Vec<_>>();
                out.push(u8::from_str_radix(std::str::from_utf8(&x)?, 16)?)
            }
            Some(d @ b'0'..=b'7') => {
                let mut n = d - b'0';
                for _ in 0..2 {
                    if let Some(d @ b'0'..=b'7') = it.peek() {
                        n = n.wrapping_mul(8).wrapping_add(*d - b'0');
                        it.next();
                    } else {
                        break;
                    }
                }
                out.push(n)
            }
            Some(x) => out.extend([b'\\', x]),
        }
    }
    Ok(out)
}

fn pool(s: &str) -> Result<(String, Vec<String>)> {
    let (name, spec) = s
        .split_once('=')
        .context("expected --pool name=value,value")?;
    ensure!(
        !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'),
        "invalid pool name"
    );
    let mut values = Vec::new();
    for v in spec.split(',') {
        if let Some((a, b)) = v.split_once("..") {
            let (a, b) = (a.parse::<u32>()?, b.parse::<u32>()?);
            ensure!(b >= a && b - a < 65536, "invalid pool range");
            values.extend((a..=b).map(|n| n.to_string()));
        } else {
            ensure!(!v.is_empty(), "empty pool entry");
            values.push(v.to_owned())
        }
    }
    let uniq = values.iter().collect::<std::collections::HashSet<_>>();
    ensure!(
        uniq.len() == values.len(),
        "duplicate resource in pool {name}"
    );
    Ok((name.to_owned(), values))
}
fn file(v: &OsStr, linked: bool) -> Source {
    Source {
        linked,
        kind: if v == "-" {
            SourceKind::Stdin
        } else {
            SourceKind::File(v.into())
        },
    }
}
fn sources(mut args: Vec<OsString>, o: &mut Options, sep: &str, fsep: &str) {
    let markers = [
        sep.to_owned(),
        format!("{sep}+"),
        fsep.to_owned(),
        format!("{fsep}+"),
    ];
    let marker = |a: &OsString| markers.iter().position(|m| a == m.as_str());
    let first = args
        .iter()
        .position(|a| marker(a).is_some())
        .unwrap_or(args.len());
    let mut parts = args.split_off(first).into_iter().peekable();
    o.template.command = args;
    while let Some(start) = parts.next() {
        let m = marker(&start).unwrap();
        let mut values = vec![];
        while parts.peek().is_some_and(|a| marker(a).is_none()) {
            let v = parts.next().unwrap();
            if m >= 2 {
                o.input.sources.push(file(&v, m == 3))
            } else {
                values.push(raw(&v))
            }
        }
        if m < 2 {
            o.input.sources.push(Source {
                linked: m == 1,
                kind: SourceKind::Values(values),
            })
        }
    }
    if o.input.sources.is_empty() {
        o.input.sources.push(file(OsStr::new("-"), false))
    }
}

pub fn parse(args: Vec<OsString>) -> Result<Options> {
    let original = shebang(args)?;
    let (cli, args) = tokenize(original.clone())?;
    let (defaults, mut prefix) = tokenize(config(&cli)?)?;
    prefix.extend(args);
    let flags = defaults.into_iter().chain(cli).collect::<Vec<_>>();
    let cpus = if flags
        .iter()
        .any(|f| f.0 == "use-sockets-instead-of-threads")
    {
        crate::limits::sockets()?
    } else if flags.iter().any(|f| {
        matches!(
            f.0,
            "use-cores-instead-of-threads" | "use-cpus-instead-of-cores"
        )
    }) {
        crate::limits::cores()?
    } else {
        crate::limits::threads()
    };
    let mut o = Options {
        cpus,
        jobs: concurrency("100%", cpus)?,
        retries: 1,
        term_seq: crate::platform::term_sequence("TERM,200,TERM,100,TERM,50,KILL,25")?,
        tmpdir: env::temp_dir(),
        buffer_limit: 1 << 20,
        memory_limit: 64 << 20,
        ..Options::default()
    };
    let shell = env::var_os("PARALLEL_SHELL").filter(|s| !s.is_empty());
    #[cfg(unix)]
    let shell = shell.or_else(|| env::var_os("SHELL"));
    o.template.shell = shell.unwrap_or_else(|| crate::platform::DEFAULT_SHELL.into());
    let mut sep = ":::".to_owned();
    let mut fsep = "::::".to_owned();
    let mut end = None;
    let mut match_patterns = Vec::new();
    let has = |name: &str| flags.iter().any(|f| f.0 == name);
    let unsafe_env = has("unsafe");
    // --silent overrides -v in either order, but leaves -t/--verbose intact.
    let silent = has("silent");
    let mut completion = None;
    let default_tag = has("tag") || has("ctag");
    let mut colored_tag = None;
    let tmux = has("tmux") || has("tmux-pane");
    if has("cat") && has("fifo") {
        return Err(Diagnostic("--fifo cannot be combined with --cat.".into()).into());
    }
    if has("retries") && (has("round-robin") || has("tee")) {
        let other = if has("round-robin") {
            "roundrobin"
        } else {
            "tee"
        };
        return Err(Diagnostic(format!("--retries cannot be combined with --{other}.")).into());
    }
    for (left, right) in [
        ("group", "ungroup"),
        ("group", "line-buffer"),
        ("ungroup", "line-buffer"),
    ] {
        if has(left) && has(right) {
            return Err(Diagnostic(format!("--{left} cannot be combined with --{right}.")).into());
        }
    }
    if has("tee") && !has("max-procs") {
        o.jobs = job_limit();
    }
    if has("tty") {
        if !has("max-procs") {
            o.jobs = 1;
        }
        if !has("group") {
            o.mode = Mode::Ungroup;
        }
    }
    let mut links = Vec::new();
    let mut pack_all = false;
    let mut start = None;
    for (k, v) in flags {
        let val = v.to_string_lossy();
        let s = &*val;
        match k {
            "plain" | "profile" | "silent" => {}
            // Local jobs inherit the caller's environment without transferring it.
            "env" => {
                if s.split(',').any(|var| var == "_") {
                    compat::require_record()?;
                }
            }
            "min-version" => o.action = Some(Action::MinVersion(s.parse()?)),
            "max-line-length-allowed" => o.action = Some(Action::MaxLength),
            "show-limits" => o.show_limits = true,
            "recordenv" => o.action = Some(Action::RecordEnv),
            "embed" => o.action = Some(Action::Embed),
            "combineexec" => o.action = Some(Action::Combine(v.into(), original.clone())),
            "debug" => o.debug = Some(s.to_owned()),
            "unsafe" | "shebang" => {}
            "filter" => o.filters.push(crate::predicate::Predicate::parse(s)?),
            "template" => {
                let spec = raw(&v);
                let pos =
                    memchr::memchr(b'=', &spec).context("expected --template input=output")?;
                let source = os(&spec[..pos]);
                let dest = os(&spec[pos + 1..]);
                ensure!(
                    !source.is_empty() && !dest.is_empty(),
                    "expected --template input=output"
                );
                let text = std::fs::read(&source).map_err(|e| {
                    Diagnostic(format!(
                        "Cannot open `{}': {}",
                        source.to_string_lossy(),
                        e.to_string().split(" (os error").next().unwrap()
                    ))
                })?;
                let body = os(&text);
                crate::template::validate_pattern(&dest)?;
                crate::template::validate_pattern(&body)?;
                o.template_sources.push(source.into());
                o.templates.push((dest, body));
            }
            "cleanup" => o.cleanup = true,
            "limit" => o.limit = Some(v),
            "memsuspend" => o.memsuspend = Some(size(s)? as u64),
            "shell-completion" => completion = Some(v),
            "help" => o.info = Some(HELP.into()),
            "version" => o.info = Some(VERSION.into()),
            "use-cores-instead-of-threads"
            | "use-cpus-instead-of-cores"
            | "use-sockets-instead-of-threads" => {}
            "number-of-cores" | "number-of-cpus" => {
                o.info = Some(crate::limits::cores()?.to_string())
            }
            "number-of-sockets" => o.info = Some(crate::limits::sockets()?.to_string()),
            "number-of-threads" => o.info = Some(crate::limits::threads().to_string()),
            "load" => {
                if let Ok(load) = load_limit(s, cpus) {
                    o.max_load = Some(load);
                    o.load_file = None;
                } else {
                    ensure!(Path::new(&v).is_file(), "invalid --load value");
                    let text = std::fs::read_to_string(&v)?;
                    o.max_load =
                        Some(load_limit(text.trim(), cpus).context("invalid --load file")?);
                    o.load_file = Some(v.into());
                }
            }
            "memfree" => o.memfree = Some(size(s)? as u64),
            "noswap" => o.noswap = true,
            "max-procs" => {
                let spec = if let Ok(value) = jobs_spec(s, cpus) {
                    o.jobs_file = None;
                    value
                } else {
                    let auto_file = s
                        .strip_suffix("auto")
                        .map(Path::new)
                        .filter(|p| p.is_file());
                    let path = auto_file.unwrap_or(Path::new(&v));
                    ensure!(path.is_file(), "invalid --jobs value");
                    let text = std::fs::read_to_string(path)?;
                    let (jobs, auto) = if text.trim().is_empty() {
                        eprintln!(
                            "parallel: Warning: {} is empty. Treated as 100%",
                            path.display()
                        );
                        (concurrency("100%", cpus)?, false)
                    } else {
                        jobs_spec(&text, cpus).context("invalid --jobs file")?
                    };
                    o.jobs_file = Some(path.into());
                    (jobs, auto || auto_file.is_some())
                };
                (o.jobs, o.auto_jobs) = spec;
                o.semaphore.jobs = Some(o.jobs);
            }
            "semaphore" => o.semaphore.enabled = true,
            "semaphore-name" => {
                o.semaphore.name = Some(s.into());
                o.semaphore.enabled = true
            }
            "semaphore-timeout" => {
                o.semaphore.timeout = Some(semaphore_timeout(s)?);
                o.semaphore.enabled = true
            }
            "wait" => {
                o.semaphore.enabled = true;
                o.semaphore.wait = true
            }
            "fg" | "bg" => {
                o.semaphore.enabled |= !tmux;
                o.terminal.fg = k == "fg";
                o.semaphore.fg = k == "fg"
            }
            "interactive" => o.terminal.interactive = true,
            "open-tty" => o.terminal.open_tty = true,
            "tty" => o.terminal.tty = true,
            "tmux" | "tmux-pane" => {
                o.terminal.tmux = true;
                o.terminal.tmux_pane |= k == "tmux-pane";
            }
            "term-seq" => o.term_seq = crate::platform::term_sequence(s)?,
            "keep-order" => o.keep = true,
            "no-keep-order" => o.keep = false,
            "group" => o.mode = Mode::Group,
            "ungroup" => o.mode = Mode::Ungroup,
            "line-buffer" => o.mode = Mode::Lines,
            "ctag" => o.color = true,
            "ctag-string" => {
                o.color = true;
                colored_tag = Some(v);
            }
            "color" => o.color = true,
            "color-failed" => o.color_failed = true,
            "latest-line" => {
                o.latest_line = true;
                o.mode = Mode::Lines;
            }
            "compress" => o.compress = true,
            "use-compress-program" => {
                ensure!(!s.trim().is_empty(), "empty compression command");
                o.compress = true;
                o.compress_program = Some(v);
            }
            "use-decompress-program" => {
                ensure!(!s.trim().is_empty(), "empty decompression command");
                o.decompress_program = Some(v);
            }
            "tag" => {}
            // Only the literal CLI value participates in GNU's fallback.
            // A tag that expands to "0" must still prefix the output.
            "tag-string" => o.tag = (!v.is_empty() && v != "0").then_some(v),
            "results" => o.results = Some(v),
            "output-as-files" => o.files = Some(b'\n'),
            "output-as-files0" => o.files = Some(0),
            "tmpdir" => o.tmpdir = v.into(),
            "work-dir" => o.workdir = Some(v),
            "v" => o.verbose = !silent,
            "verbose" => o.trace = true,
            "dry-run" => o.logs.dry_run = true,
            "null" => o.input.delimiter = Some(vec![0]),
            "delimiter" => o.input.delimiter = Some(unescape(&v)?),
            "linkinputsource" => links.push(s.parse::<i32>()? != 0),
            "link" => o.input.link = true,
            "arg-file" => o.input.sources.push(file(&v, false)),
            "arg-sep" => sep = s.to_owned(),
            "arg-file-sep" => fsep = s.to_owned(),
            "E" | "eof" => o.input.eof = Some(raw(&v)),
            "no-run-if-empty" => o.input.skip_empty = true,
            "skip-first-line" => o.input.skip_first_line = true,
            "max-args" => o.input.max_args = Some(s.parse()?),
            "max-replace-args" => {
                let n = s.parse()?;
                o.template.max_replace_args = Some(n);
                o.input.max_args = Some(n)
            }
            "max-lines" | "L" => {
                o.template.context = true;
                o.input.max_lines = Some(if s.is_empty() { 1 } else { s.parse()? })
            }
            "max-chars" => o.input.max_chars = if s == "0" { None } else { Some(size(s)?) },
            "xargs" | "m" | "X" => {
                pack_all = k == "xargs";
                o.input.xargs = true;
                o.template.context = k == "X"
            }
            "trim" => o.input.trim = Some(s.to_owned()),
            "csv" => o.input.csv = true,
            "header" => o.input.header = Some(s.to_owned()),
            "col-sep" => o.input.colsep = Some(s.to_owned()),
            "match" => match_patterns.push(s.to_owned()),
            "shuf" | "shuffle" => o.input.shuf = true,
            "quote" => o.template.quote = true,
            "shell-quote" => o.shell_quote += 1,
            "plus" => o.template.plus = true,
            "I" | "replace" => {
                o.template.replace = Some(if s.is_empty() {
                    "{}".to_owned()
                } else {
                    s.to_owned()
                })
            }
            "seqreplace" => o.template.seqreplace = Some(s.to_owned()),
            "slotreplace" => o.template.slotreplace = Some(s.to_owned()),
            "extensionreplace"
            | "basenamereplace"
            | "dirnamereplace"
            | "basenameextensionreplace" => {
                let pattern = match k {
                    "extensionreplace" => "{.}",
                    "basenamereplace" => "{/}",
                    "dirnamereplace" => "{//}",
                    _ => "{/.}",
                };
                o.template.replacements.insert(pattern.into(), s.to_owned());
            }
            "shell" => o.template.shell = v,
            "process-slot-var" => o.slot_var = Some(v),
            "timeout" => {
                (o.timeout, o.timeout_factor) = timeout(s)?;
            }
            "delay" => o.delay = duration(s)?,
            "retries" => {
                if s.contains('{') {
                    crate::template::validate_pattern(&v)?;
                    o.retry_expression = Some(v);
                    o.retries = usize::MAX;
                } else {
                    o.retry_expression = None;
                    o.retries = retry_count(s)?;
                }
            }
            "halt-on-error" => {
                o.halt = Halt::parse(s)?;
                o.propagate = true;
            }
            "fast" => o.fast = true,
            "nice" => o.nice = Some(s.parse()?),
            "joblog" => o.logs.joblog = Some(v.into()),
            "joblog-jsonl" => o.logs.jsonl = Some(v.into()),
            "joblog-sqlite" => o.logs.sqlite = Some(v.into()),
            "resume" => o.logs.resume = true,
            "resume-failed" => o.logs.resume_failed = true,
            "retry-failed" => o.logs.retry_failed = true,
            "resume-verified" => o.logs.verified = true,
            "total-jobs" => o.template.total_jobs = Some(s.parse()?),
            "eta" | "bar" | "progress" => o.progress = Some(k.into()),
            "pipe" => o.input.pipe = true,
            "pipe-part" => o.input.pipepart = true,
            "block-size" => {
                if let Some(n) = s.strip_prefix('-') {
                    o.input.blocks_per_job = Some(n.parse()?)
                } else {
                    o.input.block = size(s)?
                }
            }
            "recstart" => start = Some(v),
            "recend" => end = Some(v),
            "regexp" => o.input.regexp = true,
            "remove-rec-sep" => o.input.remove_rec_sep = true,
            "round-robin" => o.input.round_robin = true,
            "cat" => o.cat = true,
            "fifo" => o.fifo = true,
            "tee" => o.tee = true,
            "bin" => o.input.bin = Some(s.to_owned()),
            "shard" => o.input.shard = Some(s.to_owned()),
            "block-timeout" => {
                o.input.block_timeout = Some(
                    duration(s.strip_prefix('+').unwrap_or(s))
                        .map_err(|_| Diagnostic("--block-timeout must be at least 1".into()))?,
                );
            }
            "milestone" => o.input.milestone = Some(raw(&v)),
            "group-by" => o.input.group_by = Some(s.to_owned()),
            "sshlogin" if s == ":" => {}
            "pool" => {
                let (name, values) = pool(s)?;
                ensure!(
                    !o.pools.keys().any(|k| k.eq_ignore_ascii_case(&name)),
                    "duplicate pool name {name}"
                );
                o.pools.insert(name, values);
            }
            "exec" => o.template.exec = true,
            "check" => o.check = true,
            "tui" => o.tui = true,
            "summary" => o.summary = true,
            "buffer-limit" => o.buffer_limit = parse_size(s, false)?,
            "memory-limit" => o.memory_limit = parse_size(s, false)?,
            _ => bail!("unsupported GNU Parallel option: --{k}"),
        }
    }
    o.tag = o.tag.or(colored_tag).map(unquote_tag);
    if default_tag && o.tag.is_none() {
        o.tag = Some(o.template.replace.as_deref().unwrap_or("{}").into());
    }
    if let Some(shell) = completion {
        // --shell may follow --shell-completion on the command line.
        o.info = Some(if shell == "auto" {
            crate::completion::auto(&o.template.shell)?
        } else {
            crate::completion::generate(&shell.to_string_lossy())?
        });
    }
    if o.info.is_some() || o.action.is_some() {
        return Ok(o);
    }
    // An external --limit probe uses the job shell even with --exec.
    #[cfg(windows)]
    if !o.template.exec || o.limit.is_some() {
        ensure!(
            crate::platform::is_pwsh(&o.template.shell),
            "Windows shell jobs require pwsh.exe (PowerShell 7). Check --shell or PARALLEL_SHELL"
        );
    }
    ensure!(
        !sep.is_empty() && !fsep.is_empty() && sep != fsep,
        "invalid input separators"
    );
    ensure!(!cfg!(windows) || !o.fifo, "--fifo requires Unix");
    if !o.input.pipepart && (o.cat || o.fifo || o.input.group_by.is_some()) {
        o.input.pipe = true;
    }
    ensure!(
        !(o.input.round_robin && (o.cat || o.fifo || o.tee)),
        "--round-robin cannot be combined with --cat, --fifo or --tee"
    );
    ensure!(
        !o.tee || o.input.pipe || o.input.pipepart,
        "--tee requires --pipe or --pipe-part"
    );
    ensure!(
        !o.tee || o.input.group_by.is_none(),
        "--tee and --group-by cannot be combined"
    );
    ensure!(!cfg!(windows) || o.nice.is_none(), "--nice requires Unix");
    if o.input.round_robin && o.input.pipepart {
        o.input.blocks_per_job = Some(1)
    } else if !o.input.pipe {
        // 20261222 does not implicitly switch argument input to --pipe.
        o.input.round_robin = false;
    }
    let rec = |s: OsString| {
        if o.input.regexp {
            Ok(raw(&s))
        } else {
            unescape(&s)
        }
    };
    o.input.recend = if let Some(s) = end {
        if o.input.regexp && s.is_empty() && start.is_none() {
            b"(?s:.)".to_vec()
        } else {
            rec(s)?
        }
    } else if start.is_none() {
        b"\n".to_vec()
    } else {
        vec![]
    };
    if let Some(s) = start {
        o.input.recstart = rec(s)?
    }
    ensure!(
        !(o.input.pipe && o.input.pipepart),
        "--pipe and --pipe-part are mutually exclusive"
    );
    ensure!(
        !o.input.delimiter.as_ref().is_some_and(Vec::is_empty),
        "empty delimiter"
    );
    ensure!(
        o.input.blocks_per_job != Some(0) && o.input.max_lines != Some(0),
        "zero block or line count"
    );
    if o.input.pipe
        && !o.tee
        && (o.input.shuf
            || matches!(o.progress.as_deref(), Some("bar" | "eta"))
            || o.halt.is_some_and(|halt| halt.pct))
    {
        return Err(Diagnostic("--pipe is incompatible with --eta/--bar/--shuf".into()).into());
    }
    ensure!(
        o.slot_var
            .as_ref()
            .is_none_or(|v| !v.is_empty() && !raw(v).contains(&b'=')),
        "invalid slot environment variable"
    );
    ensure!(
        !o.input.round_robin || o.jobs_file.is_none(),
        "--round-robin requires a fixed concurrency"
    );
    // Neither the hash seed nor the shuffle permutation is in a sequence log.
    // Reject before any log or result file can be opened for writing.
    if o.logs.resume || o.logs.resume_failed || o.logs.verified {
        ensure!(
            !o.input.shuf && o.input.shard.is_none(),
            "--shuf and --shard cannot resume by job number because assignments can change between runs"
        );
    }
    ensure!(
        !(o.logs.resume || o.logs.resume_failed || o.logs.retry_failed)
            || o.logs.joblog.is_some()
            || o.logs.jsonl.is_some()
            || o.logs.sqlite.is_some()
            || (o.logs.resume || o.logs.resume_failed) && o.results.is_some(),
        "resume requires a joblog or --resume --results"
    );
    sources(prefix, &mut o, &sep, &fsep);
    for src in &mut o.input.sources {
        if !src.linked
            && let SourceKind::File(path) = &src.kind
            && let Some(name) = raw(path.as_os_str()).strip_prefix(b"+")
        {
            let stripped = PathBuf::from(os(name));
            if path.exists() && stripped.exists() {
                let name = stripped.display();
                return Err(Diagnostic(format!(
                    "It is unclear whether you mean +./{name} or ./+{name}"
                ))
                .into());
            }
            if !path.exists() && (stripped.exists() || name == b"-") {
                *src = file(stripped.as_os_str(), true);
            }
        }
    }
    if !links.is_empty() {
        links.extend(o.input.sources.iter().map(|s| s.linked));
        for (src, linked) in o.input.sources.iter_mut().zip(links) {
            src.linked = linked;
        }
    }
    crate::input::validate_group_by(&o.input)?;
    o.jobs = o
        .jobs
        .min(o.pools.values().map(Vec::len).min().unwrap_or(usize::MAX));
    o.template.jobs = o.jobs;
    o.input.tmpdir = Some(o.tmpdir.clone());
    o.input.jobs = if pack_all && o.input.bin.is_none() && o.input.shard.is_none() {
        1
    } else {
        o.jobs
    };
    if let Some(raw_limit) = &o.limit {
        let expr = raw_limit.to_string_lossy();
        ensure!(!expr.trim().is_empty(), "empty --limit command");
        if !cfg!(any(target_os = "linux", target_os = "macos"))
            && let [kind @ ("mem" | "load"), _] =
                expr.split_whitespace().collect::<Vec<_>>().as_slice()
        {
            bail!("--limit {kind} requires Linux or macOS");
        }
    }
    if !cfg!(any(target_os = "linux", target_os = "macos")) {
        ensure!(o.memfree.is_none(), "--memfree requires Linux or macOS");
        ensure!(
            o.memsuspend.is_none(),
            "--memsuspend requires Linux or macOS"
        );
        ensure!(o.max_load.is_none(), "--load requires Linux or macOS");
        ensure!(!o.noswap, "--noswap requires Linux or macOS");
    }
    if !unsafe_env && !o.check {
        compat::check_environment();
    }
    ensure!(cfg!(unix) || !o.terminal.tmux, "--tmux requires Unix");
    ensure!(
        !o.terminal.tmux || (!o.input.pipe && !o.input.pipepart),
        "tmux requires argument input"
    );
    crate::input::validate_distribution(&o.input)?;
    ensure!(
        !(o.auto_jobs
            && (o.input.round_robin
                || o.input.bin.is_some()
                || o.input.shard.is_some()
                || o.tee
                || o.semaphore.enabled)),
        "adaptive concurrency requires independent jobs"
    );
    if o.input.bin.is_some() || o.input.shard.is_some() {
        ensure!(
            o.jobs_file.is_none()
                && !o.tee
                && !o.input.round_robin
                && !o.cat
                && !o.fifo
                && o.retries == 1,
            "--bin and --shard require fixed concurrency without --tee, --round-robin, --cat, --fifo or retries"
        );
    }
    if o.input.milestone.is_some() {
        ensure!(
            !o.fast && !o.input.pipe && !o.input.pipepart,
            "--milestone requires regular argument input"
        );
    }
    o.template.matches = crate::template::compile_matches(&match_patterns)?;
    o.input.sizing_pipe = (o.input.pipe || o.input.pipepart) && !o.cat && !o.fifo;
    o.input.sizing_shell_quote = o.shell_quote;
    o.input.sizing_template = Some(Box::new(o.template.clone()));
    o.input.sizing_pools = o
        .pools
        .iter()
        .filter_map(|(name, values)| {
            values
                .iter()
                .max_by_key(|v| v.len())
                .map(|v| (name.clone(), v.clone()))
        })
        .collect();
    if o.logs.dry_run {
        o.shell_quote = 0
    }
    if o.shell_quote > 0 || o.logs.dry_run {
        o.logs.dry_run = true;
        o.keep = true
    }
    if o.fast {
        crate::fast::validate(&o)?;
        o.fast = !o.logs.dry_run;
    }
    crate::input::validate_options(&o.input, o.tee)?;
    if !o.pools.is_empty() {
        let pattern = regex::Regex::new(r"\{@([a-zA-Z_0-9]+)\}").unwrap();
        for word in &o.template.command {
            for cap in pattern.captures_iter(&word.to_string_lossy()) {
                ensure!(
                    o.pools.contains_key(&cap[1]),
                    "undeclared resource pool '{}'",
                    &cap[1]
                );
            }
        }
    }
    crate::template::validate_patterns(&o)?;
    ensure!(
        !o.logs.retry_failed || (!o.template.exec && o.pools.is_empty()),
        "--retry-failed replays shell commands; use --resume-failed for --exec or --pool"
    );
    ensure!(
        !o.logs.verified || (!o.input.pipe && !o.input.pipepart),
        "verified resume requires argument input"
    );
    ensure!(
        !o.logs.verified || o.logs.sqlite.is_some() || o.logs.jsonl.is_some(),
        "--resume-verified requires --joblog-sqlite or --joblog-jsonl"
    );
    if o.logs.jsonl.is_some() || o.logs.sqlite.is_some() {
        let t = &o.template;
        let argv = t.command.iter().map(|w| raw(w)).collect::<Vec<_>>();
        o.logs.template = serde_json::to_vec(&(
            1,
            argv,
            raw(&t.shell),
            (t.exec, t.quote, t.plus, t.context),
            (
                &t.replace,
                &t.slotreplace,
                &t.seqreplace,
                &t.replacements,
                t.max_replace_args,
            ),
            &match_patterns,
            o.workdir.as_deref().map(raw),
            &o.pools,
            o.slot_var.as_deref().map(raw),
        ))?;
        for (name, body) in &o.templates {
            o.logs
                .template
                .extend(serde_json::to_vec(&(raw(name), raw(body)))?);
        }
    }
    if o.cleanup && o.templates.is_empty() {
        eprintln!("parallel: Warning: --cleanup ignored as there are no remote --sshlogin.");
        o.cleanup = false;
    }
    Ok(o)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn opts(xs: &[&str]) -> Result<Options> {
        parse(
            std::iter::once(OsString::from("--plain"))
                .chain(xs.iter().map(OsString::from))
                .collect(),
        )
    }
    #[test]
    fn end_options() {
        let o = opts(&["-kj2", "echo", "-j3", ":::", "-u"]).unwrap();
        assert!(o.keep);
        assert_eq!(o.jobs, 2);
        assert_eq!(o.template.command, ["echo", "-j3"]);
        assert!(matches!(&o.input.sources[0].kind,SourceKind::Values(v) if v==&[b"-u".to_vec()]));
    }
    #[test]
    fn unambiguous_long_options_only() {
        for name in ["--dry", "--dry-r", "--DRYr", "--dry-run"] {
            let o = opts(&[name, "echo", "--jo"]).unwrap();
            assert!(o.logs.dry_run);
            assert_eq!(o.template.command, ["echo", "--jo"]);
        }
        assert!(opts(&["--keep", "--colse=,", "echo"]).unwrap().keep);
        for flag in ["--jo", "--gro", "--pi", "--poo", "--sql", "--x", "-x"] {
            assert!(opts(&[flag]).is_err(), "{flag}");
        }
    }
    #[test]
    fn inputs() {
        let o = opts(&["--jobs=2", "-a", "a", "echo", ":::", "1", "2", "::::+", "b"]).unwrap();
        assert_eq!(o.input.sources.len(), 3);
        assert!(o.input.sources[2].linked)
    }
    #[test]
    fn guards() {
        for arg in [
            "--sshlogin=remote",
            "--not-an-option",
            "--pool=foo=0,0",
            "--timeout=-1",
            "--rpl=x",
        ] {
            assert!(opts(&[arg]).is_err(), "{arg}")
        }
        assert!(opts(&["echo", "{= $_ =}"]).is_err())
    }
    #[test]
    fn units() {
        assert_eq!(size("2MiB").unwrap(), 2097152);
        assert_eq!(size("2M").unwrap(), 2097152);
        assert_eq!(size("2m").unwrap(), 2000000);
        assert_eq!(size("2MB").unwrap(), 2000000);
        assert_eq!(
            opts(&["--memory-limit", "2M"]).unwrap().memory_limit,
            2000000
        );
        assert_eq!(duration("1m30.5s").unwrap().as_millis(), 90500);
        assert_eq!(timeout("1M30.5S").unwrap().0.unwrap().as_millis(), 90500);
        assert_eq!(timeout("37.5%").unwrap(), (None, Some(0.375)));
        for invalid in [".5", "-1", "1m30", "0.1.5s", "10ms", "NaN%"] {
            assert!(timeout(invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn deadlines_respect_option_specific_syntax() {
        assert_eq!(semaphore_timeout("-1H30m").unwrap(), -5400.);
        assert_eq!(semaphore_timeout("-0.05s").unwrap(), -0.05);
        assert_eq!(semaphore_timeout("+1.5S").unwrap(), 1.5);
        assert!(semaphore_timeout("NaN").is_err());
        let o = opts(&["--block-timeout", "1M0.75s"]).unwrap();
        assert_eq!(o.input.block_timeout, Some(Duration::from_millis(60750)));
        assert!(opts(&["--block-timeout", "-1"]).is_err());
        assert!(opts(&["--block-timeout", "0.999"]).is_err());
    }

    #[test]
    fn job_file_values_use_the_same_limits_as_cli() {
        assert_eq!(jobs_spec(" auto\n", 8).unwrap(), (1, true));
        assert_eq!(
            jobs_spec("25%auto\r\n", 8).unwrap(),
            (2.min(job_limit()), true)
        );
        assert_eq!(jobs_spec("0\n", 8).unwrap(), (job_limit(), false));
        for invalid in [" ", "3xm", "4autoauto"] {
            assert!(jobs_spec(invalid, 8).is_err());
        }
    }

    #[test]
    fn signed_percentages_are_relative_to_the_cpu_count() {
        assert_eq!(concurrency("-25%", 8).unwrap(), 6.min(job_limit()));
        assert_eq!(concurrency("+12.5%", 8).unwrap(), 9.min(job_limit()));
        assert_eq!(concurrency("-33%", 3).unwrap(), 3.min(job_limit()));
        assert_eq!(concurrency("-110%", 8).unwrap(), 1);
        assert_eq!(concurrency("0%", 8).unwrap(), 1);
        assert_eq!(concurrency("0", 8).unwrap(), job_limit());
        assert_eq!(load_limit("25%", 6).unwrap(), 1.5);
        assert!(load_limit("nan", 6).is_err());
        assert!(load_limit("1+2", 6).is_err());
    }
}
