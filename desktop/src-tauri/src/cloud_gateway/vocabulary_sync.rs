use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct PersistedSyncState {
    pub(super) last_synced_revision: i64,
    pub(super) last_synced_at_ms: Option<i64>,
    pub(super) synced_active_count: u32,
    pub(super) gateway_url: String,
    // Older clients wrote remote terms into settings without preserving authorship.
    // Keep matching settings intact, but treat them as ambiguous for cloud uploads.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    synced_terms: Vec<String>,
    legacy_imports: BTreeSet<String>,
    remote_terms: BTreeMap<String, RemoteTerm>,
    acknowledged: BTreeMap<String, [u8; 32]>,
    explicit_enables: BTreeMap<String, i64>,
}

#[derive(Clone, Serialize, Deserialize)]
struct RemoteTerm {
    term: String,
    kind: VocabularyKind,
    enabled: bool,
    revision: i64,
}

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum VocabularyKind {
    Frequent,
    Liked,
    Custom,
    Confirmed,
}

impl VocabularyKind {
    fn used_locally(self) -> bool {
        matches!(self, Self::Custom | Self::Confirmed)
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct WireVocabularyEntry {
    pub(super) term: String,
    pub(super) kind: VocabularyKind,
    #[serde(default)]
    pub(super) aliases: Vec<String>,
    #[serde(default)]
    pub(super) context: Option<String>,
    #[serde(default)]
    pub(super) count: u32,
    #[serde(default = "default_true")]
    pub(super) enabled: bool,
    #[serde(default)]
    pub(super) updated_at_ms: i64,
    #[serde(default)]
    pub(super) revision: i64,
}

fn default_true() -> bool {
    true
}

impl WireVocabularyEntry {
    pub(super) fn new(term: String, kind: VocabularyKind, count: u32, enabled: bool) -> Self {
        Self {
            term,
            kind,
            aliases: Vec::new(),
            context: None,
            count,
            enabled,
            updated_at_ms: 0,
            revision: 0,
        }
    }

    fn fingerprint(&self) -> [u8; 32] {
        // A disabled source cannot change the account's state by gaining aliases
        // or observations. A transition from disabled to enabled changes the hash.
        if !self.enabled {
            return [0; 32];
        }
        let mut hash = Sha256::new();
        hash.update([self.kind as u8]);
        hash.update(self.count.to_le_bytes());
        for part in std::iter::once(self.term.as_str())
            .chain(std::iter::once(self.context.as_deref().unwrap_or_default()))
            .chain(self.aliases.iter().map(String::as_str))
        {
            hash.update((part.len() as u64).to_le_bytes());
            hash.update(part.as_bytes());
        }
        hash.finalize().into()
    }
}

#[derive(Deserialize)]
pub(super) struct WireVocabularySyncResponse {
    pub(super) revision: i64,
    pub(super) total_active: u32,
    pub(super) upserted: u32,
    pub(super) entries: Vec<WireVocabularyEntry>,
}

pub(super) struct SyncPlan {
    pub(super) entries: Vec<WireVocabularyEntry>,
    acknowledged: BTreeMap<String, [u8; 32]>,
    attempted_enables: BTreeMap<String, i64>,
}

fn key(term: &str) -> String {
    term.trim().to_lowercase()
}

impl PersistedSyncState {
    pub(super) fn initialize(
        &mut self,
        url: String,
        manual_words: &[String],
        response: &WireVocabularySyncResponse,
    ) -> u32 {
        let legacy = self.gateway_url.is_empty()
            && (self.last_synced_revision > 0 || !self.synced_terms.is_empty());
        self.gateway_url = url;
        self.acknowledged.clear();
        self.explicit_enables.clear();
        let imported = self.apply_remote(response, true);
        if legacy {
            let prior_remote: BTreeSet<_> =
                self.synced_terms.iter().map(|term| key(term)).collect();
            self.legacy_imports
                .extend(manual_words.iter().map(|term| key(term)).filter(|term| {
                    prior_remote.contains(term)
                        || self
                            .remote_terms
                            .get(term)
                            .is_some_and(|remote| remote.kind.used_locally())
                }));
        }
        self.synced_terms.clear();
        imported
    }

    pub(super) fn note_enable(&mut self, term: &str, enabled: bool) -> bool {
        let term = key(term);
        if enabled {
            let Some(remote) = self
                .remote_terms
                .get(&term)
                .filter(|remote| !remote.enabled)
            else {
                return false;
            };
            self.explicit_enables.insert(term, remote.revision) != Some(remote.revision)
        } else {
            self.explicit_enables.remove(&term).is_some()
        }
    }

    pub(super) fn note_custom_words(&mut self, before: &[String], after: &[String]) -> bool {
        let before: BTreeSet<_> = before.iter().map(|word| key(word)).collect();
        let after: BTreeSet<_> = after.iter().map(|word| key(word)).collect();
        let mut changed = false;
        for term in after.difference(&before) {
            changed |= self.legacy_imports.remove(term);
            changed |= self.note_enable(term, true);
        }
        for term in before.difference(&after) {
            changed |= self.note_enable(term, false);
        }
        changed
    }

    pub(super) fn plan(
        &self,
        candidates: Vec<WireVocabularyEntry>,
        now_ms: i64,
        full_sync: bool,
    ) -> SyncPlan {
        let mut local = BTreeMap::<String, WireVocabularyEntry>::new();
        for mut entry in candidates {
            let term_key = key(&entry.term);
            if entry.kind == VocabularyKind::Custom && self.legacy_imports.contains(&term_key) {
                continue;
            }
            let term = entry.term.trim();
            if term.is_empty()
                || term.chars().count() > 64
                || term
                    .chars()
                    .any(|ch| ch.is_control() || matches!(ch, '<' | '>'))
            {
                continue;
            }
            entry.term = term.to_owned();
            match local.entry(term_key) {
                std::collections::btree_map::Entry::Vacant(slot) => {
                    slot.insert(entry);
                }
                std::collections::btree_map::Entry::Occupied(mut slot) => {
                    let existing = slot.get();
                    if entry.kind > existing.kind
                        || (entry.kind == existing.kind && entry.enabled && !existing.enabled)
                    {
                        slot.insert(entry);
                    }
                }
            }
        }
        let mut acknowledged = BTreeMap::new();
        let mut attempted_enables = BTreeMap::new();
        let mut entries = Vec::new();
        for (term, mut entry) in local {
            let fingerprint = entry.fingerprint();
            let changed = self.acknowledged.get(&term) != Some(&fingerprint);
            let remote = self.remote_terms.get(&term);
            if let Some(observed) = self.explicit_enables.get(&term).copied() {
                if entry.enabled
                    && remote.is_some_and(|remote| !remote.enabled && remote.revision == observed)
                {
                    entry.revision = observed;
                    attempted_enables.insert(term.clone(), observed);
                }
            }
            acknowledged.insert(term, fingerprint);
            if entry.revision == 0
                && (remote.is_some_and(|remote| !remote.enabled)
                    || !(changed || full_sync && entry.enabled))
            {
                continue;
            }
            entry.updated_at_ms = now_ms;
            entries.push(entry);
        }
        SyncPlan {
            entries,
            acknowledged,
            attempted_enables,
        }
    }

    pub(super) fn apply_remote(
        &mut self,
        response: &WireVocabularySyncResponse,
        full_sync: bool,
    ) -> u32 {
        let mut imported = 0;
        let previous = full_sync.then(|| std::mem::take(&mut self.remote_terms));
        for entry in &response.entries {
            let term_key = key(&entry.term);
            let newly_recognized = entry.enabled
                && entry.kind.used_locally()
                && !previous
                    .as_ref()
                    .unwrap_or(&self.remote_terms)
                    .get(&term_key)
                    .is_some_and(|existing| existing.enabled && existing.kind.used_locally());
            if newly_recognized {
                imported += 1;
            }
            self.remote_terms.insert(
                term_key,
                RemoteTerm {
                    term: entry.term.clone(),
                    kind: entry.kind,
                    enabled: entry.enabled,
                    revision: entry.revision,
                },
            );
        }
        self.explicit_enables.retain(|term, revision| {
            self.remote_terms
                .get(term)
                .is_some_and(|remote| !remote.enabled && remote.revision == *revision)
        });
        self.last_synced_revision = response.revision;
        self.synced_active_count = response.total_active;
        imported
    }

    pub(super) fn acknowledge(&mut self, plan: SyncPlan) {
        self.acknowledged = plan.acknowledged;
        for (term, observed) in plan.attempted_enables {
            if self.explicit_enables.get(&term) == Some(&observed) {
                self.explicit_enables.remove(&term);
            }
        }
    }

    pub(super) fn reset_acknowledged(&mut self) {
        self.acknowledged.clear();
        self.explicit_enables.clear();
    }

    pub(super) fn disabled_words(&self) -> BTreeSet<String> {
        self.remote_terms
            .iter()
            .filter(|(_, entry)| !entry.enabled)
            .map(|(term, _)| term.clone())
            .collect()
    }

    pub(super) fn effective_words(&self, mut manual: Vec<String>) -> Vec<String> {
        manual.retain(|word| {
            self.remote_terms
                .get(&key(word))
                .is_none_or(|term| term.enabled)
        });
        let mut seen: BTreeSet<_> = manual.iter().map(|word| key(word)).collect();
        for (term, entry) in &self.remote_terms {
            if manual.len() >= 200 {
                break;
            }
            if entry.enabled && entry.kind.used_locally() && seen.insert(term.clone()) {
                manual.push(entry.term.clone());
            }
        }
        manual
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn response(revision: i64, entries: &str) -> WireVocabularySyncResponse {
        serde_json::from_str(&format!(
            r#"{{"revision":{revision},"upserted":0,"total_active":0,"entries":{entries}}}"#
        ))
        .unwrap()
    }

    #[test]
    fn legacy_ambiguity_keeps_settings_and_filters_tombstones_without_publishing_imports() {
        let mut state: PersistedSyncState = serde_json::from_str(
            r#"{
            "last_synced_revision":3,"synced_terms":["Imported","BOTH"]
        }"#,
        )
        .unwrap();
        let manual = vec!["Imported".into(), "Own".into(), "Both".into()];
        state.initialize(
            "https://example.test".into(),
            &manual,
            &response(
                4,
                r#"[
            {"term":"Imported","kind":"confirmed","enabled":false,"revision":4},
            {"term":"Both","kind":"custom","enabled":true,"revision":3},
            {"term":"Other Device","kind":"confirmed","enabled":true,"revision":2}
        ]"#,
            ),
        );

        let local = || {
            manual
                .iter()
                .map(|term| WireVocabularyEntry::new(term.clone(), VocabularyKind::Custom, 2, true))
                .collect()
        };
        let plan = state.plan(local(), 10, false);
        assert_eq!(
            plan.entries
                .iter()
                .map(|entry| entry.term.as_str())
                .collect::<Vec<_>>(),
            ["Own"]
        );
        assert_eq!(
            state.effective_words(manual.clone()),
            ["Own", "Both", "Other Device"]
        );
        assert_eq!(manual, ["Imported", "Own", "Both"]);
        state.acknowledge(plan);
        assert!(state.plan(local(), 1_000, false).entries.is_empty());
    }

    #[test]
    fn a_passive_local_rule_cannot_clear_a_tombstone_but_an_explicit_enable_can() {
        let mut state = PersistedSyncState::default();
        state.apply_remote(
            &response(
                12,
                r#"[{"term":"ALPHA","kind":"custom","enabled":false,"revision":12}]"#,
            ),
            false,
        );
        let local = || {
            vec![WireVocabularyEntry::new(
                "Alpha".into(),
                VocabularyKind::Confirmed,
                2,
                true,
            )]
        };
        assert!(state.plan(local(), 20, true).entries.is_empty());
        assert!(state.effective_words(vec!["Alpha".into()]).is_empty());
        assert!(state.note_enable("Alpha", true));
        let restored: PersistedSyncState =
            serde_json::from_slice(&serde_json::to_vec(&state).unwrap()).unwrap();
        assert_eq!(restored.plan(local(), 30, false).entries[0].revision, 12);
        let plan = state.plan(local(), 30, false);
        state.apply_remote(
            &response(
                13,
                r#"[{"term":"Alpha","kind":"confirmed","enabled":true,"revision":13}]"#,
            ),
            false,
        );
        state.acknowledge(plan);
        assert_eq!(state.effective_words(vec![]), ["Alpha"]);
        assert!(state.plan(local(), 40, false).entries.is_empty());
    }

    #[test]
    fn an_unchanged_local_disable_is_not_republished_after_another_device_restores_it() {
        let mut state = PersistedSyncState::default();
        let local = || {
            vec![WireVocabularyEntry::new(
                "Alpha".into(),
                VocabularyKind::Confirmed,
                2,
                false,
            )]
        };
        let plan = state.plan(local(), 15, false);
        assert!(!plan.entries[0].enabled);
        state.acknowledge(plan);
        state.apply_remote(
            &response(
                3,
                r#"[{"term":"Alpha","kind":"confirmed","enabled":true,"revision":3}]"#,
            ),
            false,
        );
        assert!(state.plan(local(), 20, true).entries.is_empty());
        assert_eq!(state.effective_words(vec![]), ["Alpha"]);
    }

    #[test]
    fn a_manual_readdition_can_claim_a_legacy_word_and_explicitly_enable_it() {
        let mut state: PersistedSyncState =
            serde_json::from_str(r#"{"last_synced_revision":7,"synced_terms":["Alpha"]}"#).unwrap();
        let word = vec!["Alpha".to_owned()];
        let local = || {
            vec![WireVocabularyEntry::new(
                "Alpha".into(),
                VocabularyKind::Custom,
                2,
                true,
            )]
        };
        state.initialize(
            "https://example.test".into(),
            &word,
            &response(
                8,
                r#"[{"term":"Alpha","kind":"custom","enabled":false,"revision":8}]"#,
            ),
        );
        assert!(!state.note_custom_words(&word, &word));
        assert!(state.plan(local(), 100, false).entries.is_empty());

        state.note_custom_words(&word, &[]);
        assert!(state.note_custom_words(&[], &word));
        let intended = state.plan(local(), 101, false);
        assert_eq!(intended.entries[0].revision, 8);

        state.apply_remote(
            &response(
                9,
                r#"[{"term":"Alpha","kind":"custom","enabled":false,"revision":9}]"#,
            ),
            false,
        );
        assert!(state.plan(local(), 102, false).entries.is_empty());
    }
}
