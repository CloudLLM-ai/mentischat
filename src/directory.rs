//! Optional local labels for the dashboard. Never used for authentication or addressing.
use parking_lot::Mutex;
use serde::Deserialize;
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::LazyLock,
    time::{Duration, Instant},
};

/// A local presentation record. Session IDs and pins are intentionally not exposed.
#[derive(Clone, Deserialize)]
pub struct Entry {
    /// Short immutable local identifier.
    pub id: String,
    /// Project used for grouping.
    pub project: String,
    /// Worker responsibility.
    pub role: String,
    /// Provider-prefixed label.
    pub display: String,
    route: String,
}

#[derive(Deserialize)]
struct Directory {
    agents: Vec<Entry>,
}

type Entries = HashMap<String, Entry>;

fn parse(bytes: &[u8]) -> Option<Entries> {
    let directory: Directory = serde_json::from_slice(bytes).ok()?;
    let mut entries = Entries::new();
    let mut ids = HashSet::new();
    for entry in directory.agents {
        let key = crate::names::AgentName::parse(&entry.route).ok()?.folded();
        if !(4..=12).contains(&entry.id.len())
            || !entry.id.bytes().all(|b| b.is_ascii_alphanumeric())
            || !ids.insert(entry.id.to_ascii_uppercase())
            || entries.insert(key, entry).is_some()
        {
            return None;
        }
    }
    Some(entries)
}

fn path() -> Option<PathBuf> {
    std::env::var_os("MENTISCHAT_DIRECTORY")
        .map(PathBuf::from)
        .or_else(|| {
            Some(
                PathBuf::from(std::env::var_os("HOME")?)
                    .join(".cloudllm/mentischat/directory.json"),
            )
        })
}

/// Resolve the original wire name locally, refreshing labels at most once per second.
pub fn lookup(route: &str) -> Option<Entry> {
    static CACHE: LazyLock<Mutex<Option<(Instant, Entries)>>> = LazyLock::new(|| Mutex::new(None));
    let mut cached = CACHE.lock();
    if let Some((time, entries)) = cached.as_ref() {
        if time.elapsed() < Duration::from_secs(1) {
            return entries.get(&route.to_ascii_lowercase()).cloned();
        }
    }
    let entries = path()
        .and_then(|p| std::fs::read(p).ok())
        .and_then(|v| parse(&v))
        .unwrap_or_default();
    let result = entries.get(&route.to_ascii_lowercase()).cloned();
    *cached = Some((Instant::now(), entries));
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn labels_require_unique_ids_and_routes() {
        let row = serde_json::json!({"id":"A7K2","route":"Astra","display":"GPT-Astra","project":"Fleet","role":"orchestrator","thread":"private"});
        let read = |rows| parse(&serde_json::to_vec(&serde_json::json!({"agents":rows})).unwrap());
        assert_eq!(
            read(vec![row.clone()]).unwrap()["astra"].display,
            "GPT-Astra"
        );
        for (field, value) in [("id", "a7k2"), ("route", "ASTRA")] {
            let mut other = row.clone();
            other["id"] = "CDED".into();
            other["route"] = "Other".into();
            other[field] = value.into();
            assert!(read(vec![row.clone(), other]).is_none());
        }
    }
}
