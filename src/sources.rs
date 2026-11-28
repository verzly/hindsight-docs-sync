use super::*;
use crate::config::Source;
use rayon::prelude::*;
use std::{
    collections::BTreeSet,
    io::{Read, Write},
    process::{Command, Stdio},
    sync::atomic::{AtomicUsize, Ordering},
};
use wait_timeout::ChildExt;
use walkdir::WalkDir;

fn git(args: &[&str], dir: Option<&Path>) -> Result<()> {
    let mut cmd = Command::new("git");
    cmd.args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(Stdio::null());
    if let Some(dir) = dir {
        cmd.current_dir(dir);
    }
    let output = cmd.output().context("Could not start Git")?;
    ensure!(
        output.status.success(),
        "Git {} failed: {}",
        args.first().unwrap_or(&""),
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(())
}

fn checkout(s: &Source, base: &Path, reference: &str) -> Result<()> {
    if !s.paths.iter().any(|path| path == ".") {
        let mut args = vec!["sparse-checkout", "set", "--cone", "--"];
        args.extend(s.paths.iter().map(String::as_str));
        git(&args, Some(base))?;
    } else {
        git(&["sparse-checkout", "disable"], Some(base))?;
    }
    git(&["reset", "--hard", "--quiet", reference], Some(base))?;
    Ok(())
}

fn repo(s: &Source, cache_root: &Path) -> Result<PathBuf> {
    let parent = cache_root.join("repos");
    let base = parent.join(&s.id);
    fs::create_dir_all(&parent)?;
    let url = s.repo.as_deref().context("Missing repository URL")?;
    // A failed clone is never published as a valid cache entry.
    if git(&["rev-parse", "--verify", "HEAD"], Some(&base)).is_err() {
        let staging = tempfile::tempdir_in(&parent)?;
        let target = staging.path().join("repo");
        let path = target.to_str().context("Invalid repository path")?;
        let mut args = vec![
            "clone",
            "--quiet",
            "--depth",
            "1",
            "--single-branch",
            "--no-checkout",
        ];
        if let Some(branch) = s.branch.as_deref() {
            args.extend(["--branch", branch]);
        }
        args.extend([url, path]);
        git(&args, None)?;
        checkout(s, &target, "HEAD")?;
        if base.exists() {
            // Preserve an invalid old cache for inspection instead of deleting it.
            fs::rename(&base, staging.path().join("invalid"))?;
        }
        fs::rename(&target, &base)?;
    } else {
        git(&["remote", "set-url", "origin", url], Some(&base))?;
        git(
            &[
                "fetch",
                "--quiet",
                "--depth",
                "1",
                "origin",
                s.branch.as_deref().unwrap_or("HEAD"),
            ],
            Some(&base),
        )?;
        checkout(s, &base, "FETCH_HEAD")?;
    }
    Ok(base)
}

fn convert(raw: &str, fmt: &str) -> Result<String> {
    let input = if fmt == "docbook" {
        regex::Regex::new(r"&([\w.:-]+);")?
            .replace_all(raw, |c: &regex::Captures| {
                if ["amp", "lt", "gt", "quot", "apos"].contains(&&c[1]) {
                    c[0].to_owned()
                } else {
                    c[1].to_owned()
                }
            })
            .into_owned()
    } else {
        raw.to_owned()
    };
    // File-backed streams avoid pipe deadlocks and support a hard process timeout.
    let mut stdin = tempfile::tempfile()?;
    stdin.write_all(input.as_bytes())?;
    use std::io::Seek;
    stdin.rewind()?;
    let mut stdout = tempfile::tempfile()?;
    let mut stderr = tempfile::tempfile()?;
    let mut child = Command::new("pandoc")
        .args(["-f", fmt, "-t", "gfm", "--wrap=none"])
        .stdin(Stdio::from(stdin))
        .stdout(Stdio::from(stdout.try_clone()?))
        .stderr(Stdio::from(stderr.try_clone()?))
        .spawn()?;
    let status = match child.wait_timeout(Duration::from_secs(120))? {
        Some(s) => s,
        None => {
            child.kill()?;
            child.wait()?;
            anyhow::bail!("Pandoc timed out after 120s")
        }
    };
    stderr.rewind()?;
    let mut err = String::new();
    stderr.read_to_string(&mut err)?;
    ensure!(status.success(), "Pandoc failed: {err}");
    stdout.rewind()?;
    let mut out = String::new();
    stdout.read_to_string(&mut out)?;
    Ok(out)
}

fn website(s: &Source, base: &Path, hidden: bool) -> Result<()> {
    let url = url::Url::parse(s.website.as_deref().unwrap())?;
    let client = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(60))
        .user_agent("HindsightDocsSync/1.0")
        .build();
    let index = client.get(url.as_str()).call()?.into_string()?;
    let links = regex::Regex::new(r#"(?i)href\s*=\s*["']([^"']+)["']"#)?;
    let root = url.path().trim_end_matches('/');
    let mut pages = BTreeSet::new();
    pages.insert(url.to_string());
    for a in links.captures_iter(&index) {
        if let Some(h) = a.get(1).map(|m| m.as_str()) {
            if let Ok(mut u) = url.join(h) {
                let p = u.path().trim_end_matches('/');
                if u.origin() == url.origin()
                    && p.strip_prefix(&format!("{root}/")).is_some_and(|v| {
                        !v.is_empty() && v.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
                    })
                {
                    u.set_fragment(None);
                    u.set_query(None);
                    pages.insert(u.to_string());
                }
            }
        }
    }
    ensure!(
        pages.len() >= 5,
        "{}: too few documentation pages; no pruning",
        s.id
    );
    fs::create_dir_all(base)?;
    let pb = progress(pages.len() as u64, "Website", hidden);
    let body_pattern =
        regex::Regex::new(r"(?is)<(?:main|article)\b[^>]*>.*?</(?:main|article)\s*>")?;
    for p in pages {
        let u = url::Url::parse(&p)?;
        let text = if p == url.as_str() {
            index.clone()
        } else {
            client.get(u.as_str()).call()?.into_string()?
        };
        let body = body_pattern
            .find(&text)
            .map(|m| m.as_str())
            .unwrap_or(&text);
        let md = convert(body, "html")?;
        ensure!(md.trim().len() >= 100, "Incomplete page {p}");
        let name = u
            .path()
            .trim_end_matches('/')
            .strip_prefix(root)
            .unwrap_or("")
            .trim_matches('/');
        fs::write(
            base.join(format!(
                "{}.md",
                if name.is_empty() { "index" } else { name }
            )),
            md,
        )?;
        pb.inc(1);
    }
    pb.finish_and_clear();
    Ok(())
}

pub fn fetch(a: &Args, data: &Path, config: &[Source]) -> Result<()> {
    let start = Instant::now();
    let cache_root = data.join(".cache");
    fs::create_dir_all(&cache_root)?;
    let stage = tempfile::tempdir_in(&cache_root)?;
    let mut seen = BTreeSet::new();
    let mut docs = Vec::new();
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(a.workers)
        .build()?;
    let total = config.iter().filter(|s| s.enabled).count();
    let mut idx = 0;
    let mut report = Vec::new();
    for s in config.iter().filter(|s| s.enabled) {
        idx += 1;
        let t = Instant::now();
        ensure!(seen.insert(s.id.clone()), "Duplicate source {}", s.id);
        eprintln!("[{idx:>2}/{total}] {}", console::style(&s.id).bold());
        let web = stage.path().join("website").join(&s.id);
        let base = if s.repo.is_some() {
            let spinner = spinner(&format!("{0}: updating repository", s.id), a.no_progress);
            let result = repo(s, &cache_root);
            spinner.finish_and_clear();
            result?
        } else if s.website.is_some() {
            website(s, &web, a.no_progress)?;
            web
        } else {
            data.join(s.local.as_deref().context("Missing source")?)
        };
        if !base.exists() && s.allow_empty {
            eprintln!(
                "        {} {:>6} docs  |  skipped: {} does not exist",
                console::style("OK").green(),
                0,
                base.display()
            );
            report.push(crate::ui::SourceReport {
                name: s.id.clone(),
                count: 0,
                cached: 0,
                download: elapsed(t),
                total: elapsed(t),
            });
            continue;
        }
        let base = base.canonicalize()?;
        let acquired = elapsed(t);
        let mut files = BTreeSet::new();
        let exts = s
            .extensions
            .clone()
            .unwrap_or_else(|| vec![".md".into(), ".mdx".into()]);
        for sub in &s.paths {
            let folder = safe_path(&base, sub)?;
            ensure!(folder.is_dir(), "Missing source directory {folder:?}");
            for e in WalkDir::new(folder)
                .follow_links(false)
                .into_iter()
                .filter_entry(|e| {
                    e.depth() == 0 || !e.file_name().to_string_lossy().starts_with('.')
                })
            {
                let e = e?;
                if e.file_type().is_file()
                    && e.path().extension().is_some_and(|x| {
                        exts.contains(&format!(".{}", x.to_string_lossy().to_lowercase()))
                    })
                {
                    files.insert(e.into_path());
                }
            }
        }
        let files: Vec<_> = files.into_iter().collect();
        let pb = progress(files.len() as u64, &s.id, a.no_progress);
        let hits = AtomicUsize::new(0);
        let cache = cache_root.join("converted").join(&s.id);
        fs::create_dir_all(&cache)?;
        let results: Vec<Result<Option<Document>>> = pool.install(|| {
            files
                .par_iter()
                .map(|p| {
                    let result: anyhow::Result<Option<Document>> = (|| {
                        let rel = p
                            .strip_prefix(&base)?
                            .to_str()
                            .context("Non UTF-8 path")?
                            .replace('\\', "/");
                        let raw = fs::read_to_string(p)?;
                        let ext = p.extension().and_then(|v| v.to_str()).unwrap_or("");
                        let md = match ext {
                            "xml" | "rst" => {
                                let key = hash(format!("pandoc-v1:{ext}:{raw}").as_bytes());
                                let cached = cache.join(key);
                                if cached.exists() {
                                    hits.fetch_add(1, Ordering::Relaxed);
                                    fs::read_to_string(cached)?
                                } else {
                                    let text = convert(
                                        &raw,
                                        if ext == "xml" { "docbook" } else { "rst" },
                                    )?;
                                    let mut f = tempfile::NamedTempFile::new_in(&cache)?;
                                    f.write_all(text.as_bytes())?;
                                    match f.persist_noclobber(&cached) {
                                        Ok(_) => {}
                                        Err(e) if cached.exists() => {
                                            drop(e);
                                        }
                                        Err(e) => return Err(e.into()),
                                    };
                                    text
                                }
                            }
                            _ => raw,
                        };
                        if md.trim().is_empty() {
                            return Ok(None);
                        };
                        let path =
                            format!("{}/{}{}", s.id, rel, if ext == "md" { "" } else { ".md" });
                        let dest = stage.path().join("docs").join(&path);
                        fs::create_dir_all(dest.parent().unwrap())?;
                        fs::write(dest, md)?;
                        Ok(Some(Document {
                            document_id: doc_id(&s.id, &rel),
                            filename: format!(
                                "{}{}",
                                p.file_name().unwrap().to_string_lossy(),
                                if ext == "md" { "" } else { ".md" }
                            ),
                            tags: vec!["docs-sync-v1".into(), s.id.clone()],
                            path,
                        }))
                    })();
                    pb.inc(1);
                    result.with_context(|| format!("Processing {}", p.display()))
                })
                .collect()
        });
        pb.finish_and_clear();
        let before = docs.len();
        for r in results {
            if let Some(d) = r? {
                docs.push(d)
            }
        }
        let count = docs.len() - before;
        ensure!(count > 0 || s.allow_empty, "Empty source {}", s.id);
        report.push(crate::ui::SourceReport {
            name: s.id.clone(),
            count,
            cached: hits.load(Ordering::Relaxed),
            download: acquired.clone(),
            total: elapsed(t),
        });
        eprintln!(
            "        {} {:>6} docs  |  {:>6} cached  |  fetch {:>8}  |  total {:>8}",
            console::style("OK").green(),
            count,
            hits.load(Ordering::Relaxed),
            acquired,
            elapsed(t)
        );
    }
    ensure!(!docs.is_empty(), "Empty corpus");
    let new = stage.path().join("docs");
    fs::write(new.join("manifest.json"), serde_json::to_vec_pretty(&docs)?)?;
    // Keep previous snapshot if publication fails.
    let output = data.join("documents");
    let backup = stage.path().join("previous");
    if output.exists() {
        fs::rename(&output, &backup)?;
    }
    if let Err(e) = fs::rename(&new, &output) {
        if backup.exists() {
            fs::rename(&backup, &output).context("Restore previous snapshot")?;
        }
        return Err(e.into());
    }
    crate::ui::summary(&report, a.no_progress);
    println!("Download: {} documents in {}", docs.len(), elapsed(start));
    Ok(())
}
