use super::*;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    thread,
};
use ureq::Agent;

#[derive(Clone, Copy)]
enum Method {
    Get,
    Post,
    Delete,
}

impl std::fmt::Display for Method {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Get => "GET",
            Self::Post => "POST",
            Self::Delete => "DELETE",
        })
    }
}

/// Spaces requests so a local API is not flooded. Zero requests per second disables pacing.
struct Limiter {
    interval: Duration,
    next: Instant,
}

impl Limiter {
    fn new(requests_per_second: f64) -> Self {
        let interval = if requests_per_second > 0.0 {
            Duration::from_secs_f64(1.0 / requests_per_second)
        } else {
            Duration::ZERO
        };
        Self {
            interval,
            next: Instant::now(),
        }
    }

    fn wait(&mut self) {
        if self.interval.is_zero() {
            return;
        }
        let now = Instant::now();
        if self.next > now {
            thread::sleep(self.next - now);
        }
        self.next = Instant::now() + self.interval;
    }
}

fn backoff(attempt: u32, retry_after: Option<f64>) -> Duration {
    let seconds = retry_after.unwrap_or_else(|| 0.5 * 2f64.powi(attempt as i32));
    let jitter = f64::from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos())
            % 500,
    ) / 1000.0;
    Duration::from_secs_f64(seconds.clamp(0.1, 60.0) + jitter)
}

struct Api {
    client: Agent,
    base: String,
    bank: String,
    key: Option<String>,
    retries: u32,
    limiter: Limiter,
}

impl Api {
    fn new(a: &Args) -> Self {
        Self {
            client: ureq::AgentBuilder::new()
                .timeout_connect(Duration::from_secs(15))
                .timeout_read(Duration::from_secs(a.timeout))
                .timeout_write(Duration::from_secs(a.timeout))
                .build(),
            base: format!("{}/v1/default/knowledge-banks", a.url.trim_end_matches('/')),
            bank: a.bank.clone(),
            key: std::env::var("HINDSIGHT_API_KEY")
                .ok()
                .or_else(|| std::env::var("HINDSIGHT_API_TOKEN").ok())
                .filter(|s| !s.is_empty()),
            retries: a.retries,
            limiter: Limiter::new(a.requests_per_second),
        }
    }

    fn call(&mut self, method: Method, path: &str, body: Option<&Value>) -> Result<(u16, Value)> {
        let mut attempt = 0;
        loop {
            self.limiter.wait();
            let url = format!("{}{path}", self.base);
            let mut request = self.client.request(&method.to_string(), &url);
            if let Some(key) = &self.key {
                request = request.set("Authorization", &format!("Bearer {key}"));
            }
            let result = match body {
                Some(body) => request.send_json(body),
                None => request.call(),
            };
            let response = match result {
                Ok(response) | Err(ureq::Error::Status(_, response)) => response,
                Err(error) => {
                    if attempt < self.retries {
                        attempt += 1;
                        thread::sleep(backoff(attempt, None));
                        continue;
                    }
                    return Err(error).with_context(|| format!("{method} {path}"));
                }
            };
            let status = response.status();
            let retry_after = response
                .header("retry-after")
                .and_then(|value| value.trim().parse::<f64>().ok());
            let text = response.into_string()?;
            if (200..300).contains(&status) {
                let value = if text.trim().is_empty() {
                    Value::Null
                } else {
                    serde_json::from_str(&text).context("Invalid JSON response")?
                };
                return Ok((status, value));
            }
            if status == 404 {
                return Ok((status, Value::String(text)));
            }
            if attempt < self.retries && (status == 408 || status == 429 || status >= 500) {
                attempt += 1;
                thread::sleep(backoff(attempt, retry_after));
                continue;
            }
            let detail: String = text.chars().take(4000).collect();
            anyhow::bail!("{method} {path}: HTTP {status}\n{detail}");
        }
    }

    fn ok(&mut self, method: Method, path: &str, body: Option<&Value>) -> Result<Value> {
        let (status, value) = self.call(method, path, body)?;
        ensure!(
            (200..300).contains(&status),
            "{method} {path}: {status}: {value}"
        );
        Ok(value)
    }

    fn ensure_bank(&mut self) -> Result<()> {
        let path = format!("/{}", self.bank);
        let (status, _) = self.call(Method::Get, &path, None)?;
        if status == 404 {
            let bank = self.bank.clone();
            self.ok(Method::Post, "", Some(&json!({ "bank_id": bank })))?;
        }
        Ok(())
    }

    fn list(&mut self) -> Result<Vec<Row>> {
        let mut rows = Vec::new();
        loop {
            let path = format!("/{}/documents?limit=500&offset={}", self.bank, rows.len());
            let value = self.ok(Method::Get, &path, None)?;
            let page: Page = serde_json::from_value(value)?;
            let count = page.documents.len();
            rows.extend(page.documents);
            if rows.len() >= page.total {
                return Ok(rows);
            }
            ensure!(count > 0, "Incomplete document listing");
        }
    }

    fn ingest(&mut self, items: &[Value]) -> Result<usize> {
        let payload = json!({
            "items": items,
            "async": false
        });
        let path = format!("/{}/ingest", self.bank);
        let value = self.ok(Method::Post, &path, Some(&payload))?;
        let ids: Vec<String> = serde_json::from_value(value["document_ids"].clone())?;
        let expected: HashSet<&str> = items
            .iter()
            .map(|i| i["document_id"].as_str().unwrap())
            .collect();
        ensure!(
            ids.iter().map(String::as_str).collect::<HashSet<_>>() == expected,
            "Incomplete ingest response"
        );
        Ok(value["unchanged_document_ids"]
            .as_array()
            .map_or(0, Vec::len))
    }
}

#[derive(Deserialize)]
struct Page {
    documents: Vec<Row>,
    total: usize,
}

#[derive(Deserialize)]
struct Row {
    document_id: String,
    status: String,
    #[serde(default)]
    error: Option<String>,
}

pub fn sync(a: &Args, data: &Path) -> Result<()> {
    let start = Instant::now();
    let root = data.join("documents");
    let docs: Vec<Document> = serde_json::from_slice(
        &fs::read(root.join("manifest.json")).context("No snapshot found; run download first")?,
    )?;
    let desired: HashSet<&str> = docs.iter().map(|d| d.document_id.as_str()).collect();
    ensure!(
        !docs.is_empty() && desired.len() == docs.len(),
        "Empty or duplicate manifest"
    );
    for d in &docs {
        let path = safe_path(&root, &d.path)?;
        ensure!(
            !fs::read_to_string(path)?.trim().is_empty(),
            "Empty document {}",
            d.path
        );
    }
    if a.dry_run {
        println!("Dry run: {} documents, no API calls", docs.len());
        return Ok(());
    }
    println!("Checking knowledge bank {}...", a.bank);
    let mut api = Api::new(a);
    api.ensure_bank()
        .context("Bank check/create failed (check server logs and KB embedding configuration)")?;
    let pb = progress(docs.len() as u64, "API ingest", a.no_progress);
    let mut unchanged = 0;
    let mut times: HashMap<String, (usize, Duration)> = HashMap::new();
    // Keep batches small and bound request bytes; oversized individual files get their own request.
    let mut i = 0;
    while i < docs.len() {
        let t = Instant::now();
        let mut batch = Vec::new();
        let mut bytes = 0;
        let first = i;
        let source = docs[i].tags.last().cloned().unwrap_or_default();
        while i < docs.len()
            && batch.len() < a.batch_size
            && docs[i].tags.last().map(String::as_str) == Some(source.as_str())
        {
            let d = &docs[i];
            let text = fs::read_to_string(safe_path(&root, &d.path)?)?;
            if !batch.is_empty() && bytes + text.len() > 256 * 1024 {
                break;
            }
            bytes += text.len();
            batch.push(json!({
                "document_id": d.document_id,
                "filename": d.filename,
                "tags": d.tags,
                "text": text
            }));
            i += 1;
        }
        pb.set_message(format!("Ingest {source}"));
        match api.ingest(&batch) {
            Ok(n) => unchanged += n,
            Err(e) => {
                pb.suspend(|| eprintln!("Batch failed ({first}..{i}): {e:#}"));
                if batch.len() == 1 {
                    return Err(e).with_context(|| {
                        format!(
                            "Document {} ({})",
                            docs[first].document_id, docs[first].path
                        )
                    });
                }
                for (j, item) in batch.iter().enumerate() {
                    unchanged += api.ingest(std::slice::from_ref(item)).with_context(|| {
                        format!(
                            "Document {} ({})",
                            docs[first + j].document_id,
                            docs[first + j].path
                        )
                    })?;
                }
            }
        }
        let entry = times.entry(source.clone()).or_default();
        entry.0 += batch.len();
        entry.1 += t.elapsed();
        pb.inc(batch.len() as u64);
        if i == docs.len() || docs[i].tags.last().map(String::as_str) != Some(source.as_str()) {
            pb.suspend(|| {
                println!(
                    "  {source}: {} uploaded/verified in {:.1}s",
                    entry.0,
                    entry.1.as_secs_f64()
                )
            });
        }
    }
    pb.finish_and_clear();
    println!("Verifying server document status...");
    let rows = api.list()?;
    let ready: HashSet<&str> = rows
        .iter()
        .filter(|r| r.status == "ready")
        .map(|r| r.document_id.as_str())
        .collect();
    if !desired.is_subset(&ready) {
        for r in rows
            .iter()
            .filter(|r| desired.contains(r.document_id.as_str()) && r.status != "ready")
            .take(10)
        {
            eprintln!("{}: {} {:?}", r.document_id, r.status, r.error);
        }
        anyhow::bail!("Not all documents ready; no pruning performed");
    }
    let stale: Vec<_> = rows
        .iter()
        .filter(|r| {
            !desired.contains(r.document_id.as_str())
                && (a.replace_all || r.document_id.starts_with(PREFIX))
        })
        .collect();
    let bar = progress(stale.len() as u64, "Prune stale", a.no_progress);
    let base = api.base.clone();
    let bank = api.bank.clone();
    for r in &stale {
        let mut url = url::Url::parse(&format!("{base}/{bank}/documents/"))?;
        url.path_segments_mut()
            .map_err(|_| anyhow::anyhow!("Invalid API URL"))?
            .pop_if_empty()
            .push(&r.document_id);
        let full = url.as_str();
        let path = full
            .strip_prefix(&base)
            .context("Invalid delete URL")?
            .to_owned();
        let (status, _) = api.call(Method::Delete, &path, None)?;
        ensure!(
            (200..300).contains(&status) || status == 404,
            "Delete failed"
        );
        bar.inc(1);
    }
    bar.finish_and_clear();
    println!(
        "Sync: {} documents | {} unchanged | {} removed | {}",
        docs.len(),
        unchanged,
        stale.len(),
        elapsed(start)
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_respects_retry_after_and_cap() {
        assert!(backoff(0, Some(3.0)) >= Duration::from_secs(3));
        assert!(backoff(10, None) <= Duration::from_secs(61));
    }
}
