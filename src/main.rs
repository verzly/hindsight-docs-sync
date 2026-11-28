mod api;
mod config;
mod sources;
mod ui;

use anyhow::{ensure, Context, Result};
use clap::{Parser, Subcommand};
use indicatif::{ProgressBar, ProgressStyle};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const PREFIX: &str = "docs-sync-v1-";

#[derive(Clone, Serialize, Deserialize)]
pub struct Document {
    pub document_id: String,
    pub filename: String,
    pub tags: Vec<String>,
    pub path: String,
}

#[derive(Clone, Copy, Subcommand)]
pub enum Mode {
    /// Download and convert the configured documentation sources.
    Download,
    /// Upload the last downloaded snapshot to the Hindsight bank. Re-run this after a failed sync.
    Sync,
    /// Download, then sync. This is the default.
    Start,
}

#[derive(Parser)]
#[command(
    version,
    about = "Download documentation sources and sync them into a Hindsight knowledge bank"
)]
pub struct Args {
    #[command(subcommand)]
    pub mode: Option<Mode>,

    /// Folder that holds the documents snapshot, source lists and cache.
    #[arg(global = true, long, env = "DOCS_SYNC_DATA_DIR", default_value = ".")]
    pub data_dir: PathBuf,

    /// A complete source list. Replaces the built-in and local lists.
    #[arg(global = true, long, env = "DOCS_SYNC_SOURCES")]
    pub sources: Option<String>,

    /// Built-in source list. Defaults to <data>/builtin-sources.json when it exists. An empty value disables it.
    #[arg(global = true, long, env = "DOCS_SYNC_BUILTIN")]
    pub builtin: Option<String>,

    /// Local source list merged over the built-in list. Defaults to <data>/sources.json. An empty value disables it.
    #[arg(global = true, long, env = "DOCS_SYNC_LOCAL")]
    pub local: Option<String>,

    /// Ignore the built-in source list.
    #[arg(global = true, long)]
    pub no_builtin: bool,

    /// Comma-separated source ids to skip.
    #[arg(global = true, long, env = "DOCS_SYNC_DISABLE", default_value = "")]
    pub disable: String,

    /// Base URL of the Hindsight API.
    #[arg(
        global = true,
        long,
        env = "HINDSIGHT_URL",
        default_value = "http://localhost:8888"
    )]
    pub url: String,

    /// Knowledge bank that receives the documents.
    #[arg(global = true, long, env = "DOCS_SYNC_BANK", default_value = "docs")]
    pub bank: String,

    /// Parallel conversion workers during download (1-32).
    #[arg(global = true, long, env = "DOCS_SYNC_WORKERS", default_value_t = 4)]
    pub workers: usize,

    /// Documents per ingest request (1-100).
    #[arg(global = true, long, env = "DOCS_SYNC_BATCH_SIZE", default_value_t = 2)]
    pub batch_size: usize,

    /// Maximum API requests per second. 0 disables pacing.
    #[arg(global = true, long, env = "DOCS_SYNC_RPS", default_value_t = 4.0)]
    pub requests_per_second: f64,

    /// Retries per failed API request.
    #[arg(global = true, long, env = "DOCS_SYNC_RETRIES", default_value_t = 4)]
    pub retries: u32,

    /// HTTP timeout in seconds.
    #[arg(global = true, long, default_value_t = 900)]
    pub timeout: u64,

    /// Validate and report without calling the API.
    #[arg(global = true, long)]
    pub dry_run: bool,

    /// Also remove documents in the bank that this corpus no longer contains.
    #[arg(global = true, long)]
    pub replace_all: bool,

    /// Required for --replace-all.
    #[arg(global = true, long)]
    pub yes: bool,

    /// Disable progress rendering.
    #[arg(global = true, long)]
    pub no_progress: bool,
}

pub fn hash(s: &[u8]) -> String {
    format!("{:x}", Sha256::digest(s))
}

pub fn doc_id(source: &str, rel: &str) -> String {
    format!("{PREFIX}{source}-{}", &hash(rel.as_bytes())[..32])
}

pub fn progress(n: u64, msg: &str, hidden: bool) -> ProgressBar {
    let p = if hidden {
        ProgressBar::hidden()
    } else {
        ProgressBar::new(n)
    };
    p.set_style(
        ProgressStyle::with_template(
            "  {msg:20} {wide_bar:.cyan/blue} {pos}/{len} {percent:>3}% | {elapsed_precise} | ETA {eta}",
        )
        .unwrap()
        .progress_chars("=>-"),
    );
    p.set_message(msg.to_owned());
    p.enable_steady_tick(Duration::from_millis(150));
    p
}

pub fn spinner(msg: &str, hidden: bool) -> ProgressBar {
    let p = if hidden {
        ProgressBar::hidden()
    } else {
        ProgressBar::new_spinner()
    };
    p.set_style(
        ProgressStyle::with_template("  {spinner:.cyan} {msg}  [{elapsed_precise}]").unwrap(),
    );
    p.set_message(msg.to_owned());
    p.enable_steady_tick(Duration::from_millis(150));
    p
}

pub fn elapsed(t: Instant) -> String {
    format!("{:.1}s", t.elapsed().as_secs_f64())
}

pub fn safe_path(root: &Path, rel: &str) -> Result<PathBuf> {
    let p = root.join(rel).canonicalize()?;
    ensure!(
        p.starts_with(root.canonicalize()?),
        "Path outside root: {rel}"
    );
    Ok(p)
}

fn validate(a: &Args) -> Result<()> {
    ensure!((1..=32).contains(&a.workers), "workers must be 1..32");
    ensure!(
        (1..=100).contains(&a.batch_size),
        "batch size must be 1..100"
    );
    ensure!(
        !a.replace_all || a.yes || a.dry_run,
        "--replace-all requires --yes"
    );
    ensure!(
        a.requests_per_second.is_finite() && a.requests_per_second >= 0.0,
        "requests per second must be 0 or more"
    );
    ensure!(a.retries <= 10, "retries must be 0..10");
    ensure!(
        !a.bank.is_empty()
            && a.bank
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.'),
        "invalid bank id {}",
        a.bank
    );
    Ok(())
}

fn main() -> Result<()> {
    let a = Args::parse();
    let start = Instant::now();
    validate(&a)?;
    let data_dir = if a.data_dir.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        a.data_dir.clone()
    };
    fs::create_dir_all(&data_dir)
        .with_context(|| format!("Cannot create data folder {}", data_dir.display()))?;
    let data = data_dir.canonicalize()?;
    let cache = data.join(".cache");
    fs::create_dir_all(&cache)?;
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(cache.join("sync.lock"))?;
    fs2::FileExt::try_lock_exclusive(&lock).context("Another sync is running")?;

    let mode = a.mode.unwrap_or(Mode::Start);
    println!(
        "{} | bank: {} | data: {}",
        console::style("Hindsight Docs Sync").bold().cyan(),
        a.bank,
        data.display()
    );

    if matches!(mode, Mode::Download | Mode::Start) {
        let list = config::load(&a, &data)?;
        println!(
            "Sources: {} enabled | workers: {} | pandoc for XML/RST",
            list.len(),
            a.workers
        );
        sources::fetch(&a, &data, &list)?;
    }
    if matches!(mode, Mode::Sync | Mode::Start) {
        api::sync(&a, &data)?;
    }

    println!(
        "{} Total: {}",
        console::style("Complete").green().bold(),
        elapsed(start)
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stable_id() {
        assert_eq!(
            doc_id("php", "abc"),
            "docs-sync-v1-php-ba7816bf8f01cfea414140de5dae2223"
        );
    }
}
