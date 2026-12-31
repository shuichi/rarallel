//! Stream input directly to a compressor. Readers launch a decompressor only
//! when ordered output reaches them, never one child per queued result.
use crate::cli::Options;
use anyhow::{Context, Result, ensure};
use std::{
    env,
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, Read, Seek},
    process::{Child, Command, Stdio},
    sync::OnceLock,
};
use tokio::io::{AsyncRead, AsyncWriteExt};

fn available(name: &str) -> bool {
    let Some(paths) = env::var_os("PATH") else {
        return false;
    };
    env::split_paths(&paths).any(|dir| {
        let path = dir.join(format!("{name}{}", env::consts::EXE_SUFFIX));
        let Ok(md) = path.metadata() else {
            return false;
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            md.is_file() && md.permissions().mode() & 0o111 != 0
        }
        #[cfg(not(unix))]
        md.is_file()
    })
}

fn default_pair() -> &'static Option<(OsString, OsString)> {
    static DEFAULT: OnceLock<Option<(OsString, OsString)>> = OnceLock::new();
    DEFAULT.get_or_init(|| {
        for name in [
            "pzstd", "lbzip2", "pbzip2", "zstd", "pixz", "lz4", "pigz", "lzop", "plzip", "lzip",
            "gzip", "lrz", "pxz", "bzip2", "lzma", "xz", "clzip",
        ] {
            if available(name) {
                return Some((format!("{name} -c -1").into(), format!("{name} -dc").into()));
            }
        }
        // GNU falls back to cat. Use the native uncompressed path so that
        // --compress is safe even on a machine without Unix utilities.
        None
    })
}

pub(super) fn enabled(o: &Options) -> bool {
    o.compress
        && (o.compress_program.is_some()
            || o.decompress_program.is_some()
            || tokio::task::block_in_place(|| default_pair().is_some()))
}

fn programs(o: &Options) -> Result<(OsString, OsString)> {
    let (name, default_decoder) = if let Some(name) = &o.compress_program {
        let mut decoder = name.clone();
        decoder.push(" -dc");
        (name.clone(), decoder)
    } else {
        tokio::task::block_in_place(|| default_pair().clone())
            .unwrap_or_else(|| ("cat".into(), "cat".into()))
    };
    let decoder = o.decompress_program.clone().unwrap_or(default_decoder);
    ensure!(!name.is_empty(), "empty compression command");
    ensure!(!decoder.is_empty(), "empty decompression command");
    Ok((name, decoder))
}

fn command(spec: &OsStr) -> Command {
    // Compression programs use the system shell independently of the job.
    let shell = if cfg!(windows) { "cmd.exe" } else { "/bin/sh" };
    crate::platform::shell_command(OsStr::new(shell), spec)
}

fn spawn(name: &OsStr, input: Stdio, output: Stdio) -> Result<tokio::process::Child> {
    tokio::process::Command::from(command(name))
        .kill_on_drop(true)
        .stdin(input)
        .stdout(output)
        .spawn()
        .with_context(|| format!("cannot run {}", name.to_string_lossy()))
}

// A live line-buffered stream cannot wait for a file to close. Use OS pipe
// backpressure and drain the decoder concurrently with feeding the encoder.
pub(super) struct Pipeline {
    encoder: tokio::process::Child,
    decoder: tokio::process::Child,
    names: (OsString, OsString),
}

impl Pipeline {
    pub(super) fn start(o: &Options) -> Result<(Self, tokio::process::ChildStdout)> {
        let names = programs(o)?;
        let (read, write) = io::pipe()?;
        let encoder = spawn(&names.0, Stdio::piped(), write.into())?;
        let mut decoder = spawn(&names.1, read.into(), Stdio::piped())?;
        let output = decoder.stdout.take().unwrap();
        Ok((
            Self {
                encoder,
                decoder,
                names,
            },
            output,
        ))
    }

    pub(super) async fn run(mut self, mut pipe: impl AsyncRead + Unpin) -> Result<bool> {
        let broken = match tokio::io::copy(&mut pipe, self.encoder.stdin.as_mut().unwrap()).await {
            Ok(_) => false,
            Err(e) if e.kind() == io::ErrorKind::BrokenPipe => {
                tokio::io::copy(&mut pipe, &mut tokio::io::sink()).await?;
                true
            }
            Err(e) => return Err(e.into()),
        };
        let (enc, dec) = tokio::try_join!(self.encoder.wait(), self.decoder.wait())?;
        if !enc.success() || broken {
            eprintln!(
                "parallel: Error: {} failed.",
                self.names.0.to_string_lossy()
            );
            return Ok(true);
        }
        ensure!(dec.success(), "{} failed.", self.names.1.to_string_lossy());
        Ok(false)
    }
}

pub(super) struct Encoder {
    child: tokio::process::Child,
    file: File,
    name: OsString,
    decoder: OsString,
    failed: bool,
}

pub(super) type Reader = Box<dyn Read + Send>;

impl Encoder {
    pub(super) async fn start(o: &Options) -> Result<Self> {
        let dir = o.tmpdir.clone();
        let (name, decoder) = programs(o)?;
        let (file, output) = tokio::task::spawn_blocking(move || -> Result<_> {
            let file = tempfile::tempfile_in(&dir).context("cannot create compressed output")?;
            let output = file.try_clone()?;
            Ok((file, output))
        })
        .await??;
        let child = spawn(&name, Stdio::piped(), output.into())?;
        Ok(Self {
            file,
            child,
            name,
            decoder,
            failed: false,
        })
    }

    pub(super) async fn write(&mut self, data: &[u8]) -> io::Result<()> {
        if let Some(stdin) = &mut self.child.stdin
            && let Err(e) = stdin.write_all(data).await
        {
            if e.kind() != io::ErrorKind::BrokenPipe {
                return Err(e);
            }
            // Continue to drain the job's pipe even if the compressor exited.
            self.failed = true;
            self.child.stdin.take();
        }
        Ok(())
    }

    pub(super) async fn finish(mut self, keep_compressed: bool) -> Result<(Reader, bool)> {
        let status = self.child.wait().await?;
        if self.failed || !status.success() {
            eprintln!("parallel: Error: {} failed.", self.name.to_string_lossy());
            return Ok((Box::new(io::empty()), true));
        }
        let mut file = self.file;
        let file = tokio::task::spawn_blocking(move || {
            file.rewind()?;
            Ok::<_, io::Error>(file)
        })
        .await??;
        if keep_compressed {
            return Ok((Box::new(file), false));
        }
        Ok((
            Box::new(Decoder {
                file: Some(file),
                program: self.decoder,
                child: None,
            }),
            false,
        ))
    }
}

struct Decoder {
    file: Option<File>,
    program: OsString,
    child: Option<Child>,
}

impl Read for Decoder {
    fn read(&mut self, dest: &mut [u8]) -> io::Result<usize> {
        if dest.is_empty() {
            return Ok(0);
        }
        if let Some(file) = self.file.take() {
            self.child = Some(
                command(&self.program)
                    .stdin(file)
                    .stdout(Stdio::piped())
                    .spawn()?,
            );
        }
        let Some(child) = &mut self.child else {
            return Ok(0);
        };
        let count = child.stdout.as_mut().unwrap().read(dest)?;
        if count == 0 {
            let status = child.wait()?;
            self.child = None;
            if !status.success() {
                return Err(io::Error::other(format!(
                    "{} failed.",
                    self.program.to_string_lossy()
                )));
            }
        }
        Ok(count)
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        if let Some(child) = &mut self.child {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}
