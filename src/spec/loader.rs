use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::error::AppError;
use crate::net::HttpClient;
use crate::net::integrity::hash_bytes;
use crate::spec::parse_raw_spec;
use crate::spec::schema::{HashAlgorithm, IncludeEntry, RawSpec};

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum SpecOrigin {
    Local(PathBuf),
    Remote(String),
}

impl SpecOrigin {
    #[must_use]
    pub fn display_label(&self) -> String {
        match self {
            Self::Local(path) => path.display().to_string(),
            Self::Remote(url) => url.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedSpec {
    pub id: String,
    pub origin: SpecOrigin,
    pub raw: RawSpec,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedSpecGraph {
    pub specs: Vec<LoadedSpec>,
}

pub trait RemoteSpecFetcher {
    fn fetch(&self, url: &str, sha256: Option<&str>) -> Result<String, AppError>;
}

pub struct NoRemoteFetcher;

impl RemoteSpecFetcher for NoRemoteFetcher {
    fn fetch(&self, url: &str, _sha256: Option<&str>) -> Result<String, AppError> {
        Err(AppError::SpecValidation(format!(
            "remote include '{url}' is not supported without a configured remote fetcher"
        )))
    }
}

pub struct HttpSpecFetcher {
    client: HttpClient,
    offline: bool,
}

impl HttpSpecFetcher {
    #[must_use]
    pub const fn new(client: HttpClient, offline: bool) -> Self {
        Self { client, offline }
    }
}

impl RemoteSpecFetcher for HttpSpecFetcher {
    fn fetch(&self, url: &str, expected_sha256: Option<&str>) -> Result<String, AppError> {
        if self.offline {
            return Err(AppError::Preflight(format!(
                "cannot fetch remote include '{url}' while --offline is enabled"
            )));
        }
        if !url.starts_with("https://") && !url.starts_with("http://") {
            return Err(AppError::SpecValidation(format!(
                "unsupported remote include url '{url}'; expected https:// or http://"
            )));
        }

        let body = self.client.get_text(url)?;
        if let Some(expected) = expected_sha256 {
            let normalized = expected.trim().to_ascii_lowercase();
            let actual = hash_bytes(body.as_bytes(), HashAlgorithm::Sha256);
            if actual != normalized {
                return Err(AppError::SpecValidation(format!(
                    "sha256 mismatch for remote include '{url}': expected {normalized}, got {actual}"
                )));
            }
        }
        Ok(body)
    }
}

pub fn load_spec(spec_ref: &str, fetcher: &dyn RemoteSpecFetcher) -> Result<ResolvedSpecGraph, AppError> {
    if spec_ref.starts_with("https://") || spec_ref.starts_with("http://") {
        let mut active_stack = Vec::new();
        let mut visited = HashSet::new();
        let mut specs = Vec::new();
        load_recursive(
            SpecOrigin::Remote(spec_ref.to_owned()),
            None,
            fetcher,
            &mut active_stack,
            &mut visited,
            &mut specs,
        )?;
        return Ok(ResolvedSpecGraph { specs });
    }
    load_local_spec_with_fetcher(Path::new(spec_ref), fetcher)
}

pub fn load_local_spec(path: &Path) -> Result<ResolvedSpecGraph, AppError> {
    load_local_spec_with_fetcher(path, &NoRemoteFetcher)
}

pub fn load_local_spec_with_fetcher(
    path: &Path,
    fetcher: &dyn RemoteSpecFetcher,
) -> Result<ResolvedSpecGraph, AppError> {
    let canonical = std::fs::canonicalize(path).map_err(|err| AppError::io(path, err))?;
    let mut active_stack = Vec::new();
    let mut visited = HashSet::new();
    let mut specs = Vec::new();

    load_recursive(
        SpecOrigin::Local(canonical),
        None,
        fetcher,
        &mut active_stack,
        &mut visited,
        &mut specs,
    )?;

    Ok(ResolvedSpecGraph { specs })
}

fn load_recursive(
    origin: SpecOrigin,
    expected_sha256: Option<&str>,
    fetcher: &dyn RemoteSpecFetcher,
    active_stack: &mut Vec<SpecOrigin>,
    visited: &mut HashSet<SpecOrigin>,
    out: &mut Vec<LoadedSpec>,
) -> Result<(), AppError> {
    if let Some(cycle_start) = active_stack.iter().position(|item| item == &origin) {
        let mut chain: Vec<String> = active_stack[cycle_start..]
            .iter()
            .map(SpecOrigin::display_label)
            .collect();
        chain.push(origin.display_label());
        return Err(AppError::SpecValidation(format!(
            "circular include detected: {}",
            chain.join(" -> ")
        )));
    }

    if visited.contains(&origin) {
        return Ok(());
    }

    let yaml = match &origin {
        SpecOrigin::Local(path) => std::fs::read_to_string(path).map_err(|err| AppError::io(path, err))?,
        SpecOrigin::Remote(url) => fetcher.fetch(url, expected_sha256)?,
    };

    let raw = parse_raw_spec(&yaml)
        .map_err(|err| AppError::SpecValidation(format!("in '{}': {err}", origin.display_label())))?;

    active_stack.push(origin.clone());

    for include in &raw.includes {
        match include {
            IncludeEntry::Local(rel_or_abs) => {
                let target_path = resolve_local_include(&origin, rel_or_abs)?;
                let canonical = std::fs::canonicalize(&target_path).map_err(|err| AppError::io(&target_path, err))?;
                load_recursive(SpecOrigin::Local(canonical), None, fetcher, active_stack, visited, out)?;
            }
            IncludeEntry::Remote(remote) => {
                load_recursive(
                    SpecOrigin::Remote(remote.url.clone()),
                    remote.sha256.as_deref(),
                    fetcher,
                    active_stack,
                    visited,
                    out,
                )?;
            }
        }
    }

    active_stack.pop();
    visited.insert(origin.clone());

    let id = derive_spec_id(&origin);
    out.push(LoadedSpec { id, origin, raw });
    Ok(())
}

fn resolve_local_include(parent: &SpecOrigin, include_path: &str) -> Result<PathBuf, AppError> {
    let candidate = Path::new(include_path);
    if candidate.is_absolute() {
        return Ok(candidate.to_path_buf());
    }

    match parent {
        SpecOrigin::Local(parent_file) => {
            let base_dir = parent_file.parent().unwrap_or_else(|| Path::new("."));
            Ok(base_dir.join(candidate))
        }
        SpecOrigin::Remote(url) => Err(AppError::SpecValidation(format!(
            "remote spec '{url}' cannot include relative local path '{include_path}'"
        ))),
    }
}

fn derive_spec_id(origin: &SpecOrigin) -> String {
    match origin {
        SpecOrigin::Local(path) => path
            .file_stem()
            .and_then(|s| s.to_str())
            .map_or_else(|| path.display().to_string(), ToOwned::to_owned),
        SpecOrigin::Remote(url) => url.clone(),
    }
}
