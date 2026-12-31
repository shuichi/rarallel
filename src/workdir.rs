//! Working directories belong to individual children, never to the runner.
use crate::{cli::Options, model::Job, template};
use anyhow::{Context, Result, ensure};
use std::{
    collections::BTreeMap,
    ffi::OsStr,
    path::{Path, PathBuf},
};

pub(crate) struct Workdir {
    path: PathBuf,
    temporary: Option<tempfile::TempDir>,
}

impl Workdir {
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for Workdir {
    fn drop(&mut self) {
        // Jobs can leave a large tree behind. Finish removal before returning
        // the slot, but let Tokio schedule other jobs while we wait for I/O.
        if let Some(dir) = self.temporary.take() {
            tokio::task::block_in_place(|| drop(dir));
        }
    }
}

/// GNU creates the directory before writing templates, even in a dry run.
/// Only the literal option "..." requests automatic deletion. A replacement
/// value must never turn a named directory into a cleanup target.
pub(crate) fn prepare(
    o: &Options,
    job: &Job,
    slot: usize,
    resources: &BTreeMap<String, String>,
) -> Result<Option<Workdir>> {
    let Some(pattern) = o.workdir.as_deref() else {
        return Ok(None);
    };
    if pattern.is_empty() || pattern == OsStr::new("0") || pattern == OsStr::new(".") {
        return Ok(None);
    }
    if pattern == OsStr::new("...") {
        let dir = tokio::task::block_in_place(|| tempfile::tempdir_in(&o.tmpdir))
            .context("creating temporary working directory")?;
        return Ok(Some(Workdir {
            path: dir.path().to_owned(),
            temporary: Some(dir),
        }));
    }
    let dir = PathBuf::from(template::expand(
        &o.template,
        job,
        slot,
        resources,
        pattern,
    )?);
    ensure!(!dir.as_os_str().is_empty(), "empty expanded --workdir");
    tokio::task::block_in_place(|| std::fs::create_dir_all(&dir))
        .with_context(|| format!("creating working directory {}", dir.display()))?;
    Ok(Some(Workdir {
        path: dir,
        temporary: None,
    }))
}
