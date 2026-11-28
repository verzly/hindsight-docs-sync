use super::*;
use std::collections::{HashMap, HashSet};

#[derive(Clone, Deserialize)]
pub struct Source {
    pub id: String,
    pub repo: Option<String>,
    #[serde(rename = "ref")]
    pub branch: Option<String>,
    pub website: Option<String>,
    pub local: Option<String>,
    pub paths: Vec<String>,
    pub extensions: Option<Vec<String>>,
    #[serde(default = "enabled")]
    pub enabled: bool,
    #[serde(default)]
    pub allow_empty: bool,
}

fn enabled() -> bool {
    true
}

fn read_list(path: &Path) -> Result<Vec<Source>> {
    let text = fs::read_to_string(path)
        .with_context(|| format!("Cannot read source list {}", path.display()))?;
    let list: Vec<Source> = serde_json::from_str(&text)
        .with_context(|| format!("Invalid source list {}", path.display()))?;
    let mut seen = HashSet::new();
    for source in &list {
        ensure!(
            !source.id.is_empty()
                && source
                    .id
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'),
            "{}: invalid source id {:?}",
            path.display(),
            source.id
        );
        ensure!(
            seen.insert(source.id.clone()),
            "{}: duplicate source {}",
            path.display(),
            source.id
        );
        ensure!(
            [
                source.repo.is_some(),
                source.website.is_some(),
                source.local.is_some()
            ]
            .into_iter()
            .filter(|v| *v)
            .count()
                == 1,
            "{}: source {} needs exactly one of repo, website or local",
            path.display(),
            source.id
        );
        ensure!(
            !source.paths.is_empty(),
            "{}: source {} has no paths",
            path.display(),
            source.id
        );
        if let Some(extensions) = &source.extensions {
            ensure!(
                !extensions.is_empty() && extensions.iter().all(|e| e.starts_with('.')),
                "{}: source {} has invalid extensions",
                path.display(),
                source.id
            );
        }
    }
    Ok(list)
}

fn disabled(value: &str) -> HashSet<&str> {
    value
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect()
}

/// Merge lists by id. A later list replaces an earlier entry and keeps its position.
fn merge(lists: Vec<Vec<Source>>, disable: &str) -> Vec<Source> {
    let mut sources: Vec<Source> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    for list in lists {
        for source in list {
            match index.get(&source.id) {
                Some(&i) => sources[i] = source,
                None => {
                    index.insert(source.id.clone(), sources.len());
                    sources.push(source);
                }
            }
        }
    }
    let disabled = disabled(disable);
    sources.retain(|s| s.enabled && !disabled.contains(s.id.as_str()));
    sources
}

fn optional_path(value: &Option<String>) -> Option<Option<PathBuf>> {
    value.as_ref().map(|value| {
        let value = value.trim();
        (!value.is_empty()).then(|| PathBuf::from(value))
    })
}

pub fn load(a: &Args, data: &Path) -> Result<Vec<Source>> {
    let lists = if let Some(sources) = optional_path(&a.sources).flatten() {
        vec![read_list(&sources)?]
    } else {
        let mut lists = Vec::new();
        if !a.no_builtin {
            // An explicitly empty --builtin disables the built-in list even when the file exists.
            let builtin = match optional_path(&a.builtin) {
                Some(builtin) => builtin,
                None => {
                    let path = data.join("builtin-sources.json");
                    path.is_file().then_some(path)
                }
            };
            if let Some(path) = builtin {
                lists.push(read_list(&path)?);
            }
        }
        let local = match optional_path(&a.local) {
            Some(local) => local,
            None => Some(data.join("sources.json")),
        };
        if let Some(local) = local.filter(|path| path.is_file()) {
            lists.push(read_list(&local)?);
        }
        lists
    };
    let sources = merge(lists, &a.disable);
    ensure!(
        !sources.is_empty(),
        "No enabled sources. Check --sources, --builtin, --local and --disable."
    );
    Ok(sources)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(id: &str, repo: &str, enabled: bool) -> Source {
        Source {
            id: id.into(),
            repo: Some(repo.into()),
            branch: None,
            website: None,
            local: None,
            paths: vec![".".into()],
            extensions: None,
            enabled,
            allow_empty: false,
        }
    }

    #[test]
    fn local_replaces_builtin_and_keeps_order() {
        let builtin = vec![
            source("a", "https://example.com/a", true),
            source("b", "https://example.com/b", true),
        ];
        let local = vec![
            source("b", "https://example.com/b2", true),
            source("c", "https://example.com/c", true),
        ];
        let merged = merge(vec![builtin, local], "");
        assert_eq!(
            merged.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(),
            ["a", "b", "c"]
        );
        assert_eq!(merged[1].repo.as_deref(), Some("https://example.com/b2"));
    }

    #[test]
    fn disable_and_enabled_flag_filter() {
        let list = vec![
            source("a", "https://example.com/a", true),
            source("b", "https://example.com/b", true),
        ];
        let merged = merge(vec![list], " b ");
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].id, "a");

        let off = vec![source("a", "https://example.com/a", false)];
        assert!(merge(vec![off], "").is_empty());
    }
}
