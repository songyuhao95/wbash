use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::shell_text;

/// Bash-compatible lookup table for external commands, shared by command
/// execution, the `hash` builtin and the dynamic `BASH_CMDS` array.
#[derive(Clone, Default, Deserialize, Serialize)]
pub(crate) struct CommandCache {
    buckets: BTreeMap<u8, Vec<CommandEntry>>,
}

#[derive(Clone, Deserialize, Serialize)]
struct CommandEntry {
    key: String,
    path: String,
    times_found: u32,
}

impl CommandCache {
    fn bucket(key: &str) -> u8 {
        let hash = shell_text::bytes(key).iter().fold(0u32, |hash, byte| {
            hash.wrapping_mul(16_777_619) ^ u32::from(*byte)
        });
        (hash & 63) as u8
    }

    fn entry_mut(&mut self, key: &str) -> Option<&mut CommandEntry> {
        self.buckets
            .get_mut(&Self::bucket(key))?
            .iter_mut()
            .find(|entry| entry.key == key)
    }

    /// Look up a command the way bash does while executing it, counting the hit.
    pub(crate) fn search(&mut self, key: &str) -> Option<String> {
        let entry = self.entry_mut(key)?;
        entry.times_found = entry.times_found.saturating_add(1);
        Some(entry.path.clone())
    }

    pub(crate) fn insert(&mut self, key: &str, path: String, times_found: u32) {
        let bucket = self.buckets.entry(Self::bucket(key)).or_default();
        if let Some(entry) = bucket.iter_mut().find(|entry| entry.key == key) {
            entry.path = path;
            entry.times_found = times_found;
        } else {
            bucket.push(CommandEntry {
                key: key.to_owned(),
                path,
                times_found,
            });
        }
    }

    pub(crate) fn remove(&mut self, key: &str) -> bool {
        let bucket = Self::bucket(key);
        let Some(entries) = self.buckets.get_mut(&bucket) else {
            return false;
        };
        let Some(index) = entries.iter().position(|entry| entry.key == key) else {
            return false;
        };
        entries.remove(index);
        if entries.is_empty() {
            self.buckets.remove(&bucket);
        }
        true
    }

    pub(crate) fn clear(&mut self) {
        self.buckets.clear();
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.buckets.is_empty()
    }

    /// Entries in bash hash-table walk order: ascending bucket, newest first.
    pub(crate) fn entries(&self) -> impl Iterator<Item = (&str, &str, u32)> {
        self.buckets.values().flat_map(|bucket| {
            bucket
                .iter()
                .rev()
                .map(|entry| (entry.key.as_str(), entry.path.as_str(), entry.times_found))
        })
    }
}
