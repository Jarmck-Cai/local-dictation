//! SQLite-backed cross-device vocabulary synchronization store.
//!
//! Only vocabulary rules, technical terms, counts, and timestamps are stored here.
//! Audio bytes and full dictation transcripts are NEVER stored on the gateway.

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_SYNC_BATCH: usize = 2_000;
const MAX_TOTAL_ROWS: i64 = 5_000;
const MAX_ALIASES: usize = 20;
const OPENAI_BUDGET_STORE_ERROR: &str = "openai_monthly_budget_store_unavailable";

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS gateway_meta (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    revision INTEGER NOT NULL DEFAULT 0
);
INSERT OR IGNORE INTO gateway_meta (id, revision) VALUES (1, 0);

CREATE TABLE IF NOT EXISTS gateway_vocabulary (
    normalized TEXT PRIMARY KEY,
    term TEXT NOT NULL,
    kind TEXT NOT NULL,
    aliases_json TEXT NOT NULL DEFAULT '[]',
    context TEXT,
    count INTEGER NOT NULL DEFAULT 1,
    enabled INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    updated_at_ms INTEGER NOT NULL,
    revision INTEGER NOT NULL,
    updated_by TEXT NOT NULL DEFAULT ''
);
CREATE INDEX IF NOT EXISTS idx_gateway_vocab_revision ON gateway_vocabulary(revision);
CREATE INDEX IF NOT EXISTS idx_gateway_vocab_active ON gateway_vocabulary(enabled, kind, count DESC);

CREATE TABLE IF NOT EXISTS gateway_asr_usage (
    provider TEXT PRIMARY KEY,
    period INTEGER NOT NULL,
    used INTEGER NOT NULL CHECK (used >= 0)
);

CREATE TABLE IF NOT EXISTS gateway_openai_monthly_usage (
    month_utc TEXT PRIMARY KEY NOT NULL,
    used_micros INTEGER NOT NULL CHECK (used_micros >= 0)
) STRICT;
"#;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VocabularyKind {
    Confirmed,
    Custom,
    Liked,
    Frequent,
}

impl VocabularyKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Confirmed => "confirmed",
            Self::Custom => "custom",
            Self::Liked => "liked",
            Self::Frequent => "frequent",
        }
    }

    pub fn parse_kind(value: &str) -> Self {
        match value {
            "confirmed" => Self::Confirmed,
            "custom" => Self::Custom,
            "liked" => Self::Liked,
            _ => Self::Frequent,
        }
    }

    fn priority(self) -> u8 {
        match self {
            Self::Confirmed => 4,
            Self::Custom => 3,
            Self::Liked => 2,
            Self::Frequent => 1,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VocabularySyncEntry {
    pub term: String,
    #[serde(default = "default_kind")]
    pub kind: VocabularyKind,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub context: Option<String>,
    #[serde(default = "default_count")]
    pub count: u32,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    #[serde(default)]
    pub updated_at_ms: i64,
    /// Outgoing writes carry zero for an ordinary observation, or the observed
    /// tombstone revision for an explicit re-enable. Responses carry the row revision.
    #[serde(default)]
    pub revision: i64,
}

fn default_kind() -> VocabularyKind {
    VocabularyKind::Frequent
}

fn default_count() -> u32 {
    1
}

fn default_enabled() -> bool {
    true
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct VocabularySyncRequest {
    #[serde(default)]
    pub since_revision: i64,
    #[serde(default)]
    pub entries: Vec<VocabularySyncEntry>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VocabularySyncResponse {
    pub revision: i64,
    pub total_active: u32,
    pub upserted: u32,
    pub entries: Vec<VocabularySyncEntry>,
}

pub struct VocabularyStore {
    conn: Mutex<Connection>,
}

impl VocabularyStore {
    pub fn open(path: &Path) -> Result<Self, String> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("failed to create gateway db directory: {e}"))?;
            }
        }
        let conn =
            Connection::open(path).map_err(|e| format!("failed to open gateway sqlite db: {e}"))?;
        Self::init_connection(conn)
    }

    pub fn open_in_memory() -> Result<Self, String> {
        let conn = Connection::open_in_memory()
            .map_err(|e| format!("failed to open in-memory db: {e}"))?;
        Self::init_connection(conn)
    }

    fn init_connection(conn: Connection) -> Result<Self, String> {
        conn.busy_timeout(std::time::Duration::from_millis(1_000))
            .map_err(|e| format!("failed to set busy_timeout: {e}"))?;
        conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;")
            .map_err(|e| format!("failed to set sqlite pragmas: {e}"))?;
        conn.execute_batch(SCHEMA)
            .map_err(|e| format!("failed to initialize vocabulary schema: {e}"))?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    pub(crate) fn reserve_asr_usage(
        &self,
        provider: &str,
        period: i64,
        units: i64,
        limit: i64,
    ) -> Result<bool, &'static str> {
        if units <= 0 || units > limit {
            return Ok(false);
        }
        let conn = self
            .conn
            .lock()
            .map_err(|_| "asr_usage_store_unavailable")?;
        let changed = conn
            .execute(
                "INSERT INTO gateway_asr_usage(provider, period, used) VALUES (?1, ?2, ?3)
             ON CONFLICT(provider) DO UPDATE SET period=excluded.period,
             used=CASE WHEN gateway_asr_usage.period = excluded.period
                       THEN gateway_asr_usage.used + excluded.used ELSE excluded.used END
             WHERE gateway_asr_usage.period < excluded.period
                OR (gateway_asr_usage.period = excluded.period AND gateway_asr_usage.used <= ?4)",
                params![provider, period, units, limit - units],
            )
            .map_err(|_| "asr_usage_store_unavailable")?;
        Ok(changed != 0)
    }

    pub(crate) fn exhaust_asr_quota(
        &self,
        provider: &str,
        period: i64,
        limit: i64,
    ) -> Result<(), &'static str> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| "asr_usage_store_unavailable")?;
        conn.execute(
            "UPDATE gateway_asr_usage SET used = MAX(used, ?3) WHERE provider = ?1 AND period = ?2",
            params![provider, period, limit],
        )
        .map_err(|_| "asr_usage_store_unavailable")?;
        Ok(())
    }

    pub(crate) fn record_openai_monthly_opening(
        &self,
        month_utc: &str,
        opening_micros: i64,
    ) -> Result<(), &'static str> {
        let conn = self.conn.lock().map_err(|_| OPENAI_BUDGET_STORE_ERROR)?;
        conn.execute(
            "INSERT INTO gateway_openai_monthly_usage(month_utc, used_micros) VALUES (?1, ?2)
             ON CONFLICT(month_utc) DO UPDATE SET used_micros = excluded.used_micros
             WHERE gateway_openai_monthly_usage.used_micros < excluded.used_micros",
            params![month_utc, opening_micros],
        )
        .map_err(|_| OPENAI_BUDGET_STORE_ERROR)?;
        Ok(())
    }

    pub(crate) fn reserve_openai_monthly_usage(
        &self,
        utc_time: &str,
        micros: i64,
        limit_micros: i64,
    ) -> Result<bool, &'static str> {
        if micros <= 0 || micros > limit_micros {
            return Ok(false);
        }
        let conn = self.conn.lock().map_err(|_| OPENAI_BUDGET_STORE_ERROR)?;
        // Reserve and check the cap in one SQLite write, including across connections.
        let changed = conn
            .execute(
                "INSERT INTO gateway_openai_monthly_usage(month_utc, used_micros)
                 VALUES (strftime('%Y-%m', ?1), ?2)
                 ON CONFLICT(month_utc) DO UPDATE
                 SET used_micros = gateway_openai_monthly_usage.used_micros + excluded.used_micros
                 WHERE gateway_openai_monthly_usage.used_micros <= ?3",
                params![utc_time, micros, limit_micros - micros],
            )
            .map_err(|_| OPENAI_BUDGET_STORE_ERROR)?;
        Ok(changed != 0)
    }

    pub fn summary(&self) -> Result<(i64, u32), &'static str> {
        let conn = self.conn.lock().map_err(|_| "vocab_db_locked")?;
        let revision: i64 = conn
            .query_row("SELECT revision FROM gateway_meta WHERE id = 1", [], |r| {
                r.get(0)
            })
            .map_err(|_| "vocab_db_read_failed")?;
        let active: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM gateway_vocabulary WHERE enabled = 1",
                [],
                |r| r.get(0),
            )
            .map_err(|_| "vocab_db_read_failed")?;
        Ok((revision, active.clamp(0, i64::from(u32::MAX)) as u32))
    }

    pub fn list_since(&self, since_revision: i64) -> Result<VocabularySyncResponse, &'static str> {
        let conn = self.conn.lock().map_err(|_| "vocab_db_locked")?;
        Self::read_delta(&conn, since_revision.max(0), 0)
    }

    pub fn sync(
        &self,
        device_id: &str,
        req: VocabularySyncRequest,
    ) -> Result<VocabularySyncResponse, &'static str> {
        if req.entries.len() > MAX_SYNC_BATCH {
            return Err("vocabulary_sync_batch_too_large");
        }
        let now = now_ms();
        let mut conn = self.conn.lock().map_err(|_| "vocab_db_locked")?;
        let tx = conn.transaction().map_err(|_| "vocab_db_tx_failed")?;

        let mut current_rev: i64 = tx
            .query_row("SELECT revision FROM gateway_meta WHERE id = 1", [], |r| {
                r.get(0)
            })
            .map_err(|_| "vocab_db_read_failed")?;
        let mut total_rows: i64 = tx
            .query_row("SELECT COUNT(*) FROM gateway_vocabulary", [], |r| r.get(0))
            .map_err(|_| "vocab_db_read_failed")?;

        let mut upserted: u32 = 0;

        for incoming in req.entries {
            let Some(cleaned) = sanitize_entry(incoming, now) else {
                continue;
            };
            let normalized = cleaned.term.to_lowercase();

            struct ExistingRow {
                term: String,
                kind_str: String,
                aliases_json: String,
                context: Option<String>,
                count: u32,
                enabled: bool,
                updated_at_ms: i64,
                revision: i64,
            }

            let existing: Option<ExistingRow> = tx
                .query_row(
                    "SELECT term, kind, aliases_json, context, count, enabled, updated_at_ms, revision
                     FROM gateway_vocabulary WHERE normalized = ?1",
                    [&normalized],
                    |r| {
                        Ok(ExistingRow {
                            term: r.get(0)?,
                            kind_str: r.get(1)?,
                            aliases_json: r.get(2)?,
                            context: r.get(3)?,
                            count: r.get::<_, i64>(4)?.clamp(1, i64::from(u32::MAX)) as u32,
                            enabled: r.get::<_, i64>(5)? != 0,
                            updated_at_ms: r.get(6)?,
                            revision: r.get(7)?,
                        })
                    },
                )
                .optional()
                .map_err(|_| "vocab_db_read_failed")?;

            match existing {
                None => {
                    if cleaned.revision > 0 {
                        continue;
                    }
                    if total_rows >= MAX_TOTAL_ROWS {
                        return Err("vocabulary_capacity_exceeded");
                    }
                    current_rev = current_rev.saturating_add(1);
                    let aliases_json =
                        serde_json::to_string(&cleaned.aliases).unwrap_or_else(|_| "[]".into());
                    tx.execute(
                        "INSERT INTO gateway_vocabulary
                         (normalized, term, kind, aliases_json, context, count, enabled, updated_at_ms, revision, updated_by)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                        params![
                            normalized,
                            cleaned.term,
                            cleaned.kind.as_str(),
                            aliases_json,
                            cleaned.context,
                            cleaned.count,
                            i64::from(cleaned.enabled),
                            cleaned.updated_at_ms,
                            current_rev,
                            device_id,
                        ],
                    )
                    .map_err(|_| "vocab_db_write_failed")?;
                    total_rows += 1;
                    upserted += 1;
                }
                Some(ex) => {
                    // A refresh from an older client can contain an enabled copy
                    // of a downloaded term with an arbitrarily fresh timestamp.
                    let explicit_enable = cleaned.enabled && cleaned.revision > 0;
                    if explicit_enable && (ex.enabled || cleaned.revision != ex.revision) {
                        continue;
                    }
                    if !ex.enabled && !explicit_enable {
                        continue;
                    }

                    let ex_kind = VocabularyKind::parse_kind(&ex.kind_str);
                    let ex_aliases: Vec<String> =
                        serde_json::from_str(&ex.aliases_json).unwrap_or_default();

                    let incoming_newer = cleaned.updated_at_ms >= ex.updated_at_ms;
                    let incoming_higher_kind =
                        cleaned.enabled && cleaned.kind.priority() > ex_kind.priority();

                    let merged_kind = if incoming_higher_kind
                        || (incoming_newer && !cleaned.enabled)
                        || ex_kind.priority() < cleaned.kind.priority()
                    {
                        cleaned.kind
                    } else {
                        ex_kind
                    };

                    let merged_term = if incoming_higher_kind
                        || (incoming_newer && cleaned.kind.priority() >= ex_kind.priority())
                    {
                        cleaned.term
                    } else {
                        ex.term.clone()
                    };

                    let merged_enabled = if explicit_enable || incoming_newer {
                        cleaned.enabled
                    } else {
                        ex.enabled
                    };

                    let merged_context = if incoming_newer && cleaned.context.is_some() {
                        cleaned.context
                    } else {
                        ex.context.clone().or(cleaned.context)
                    };

                    let merged_aliases = merge_aliases(&ex_aliases, &cleaned.aliases);
                    let merged_count = ex.count.max(cleaned.count);
                    let merged_updated_at = ex.updated_at_ms.max(cleaned.updated_at_ms);

                    let unchanged = merged_term == ex.term
                        && merged_kind == ex_kind
                        && merged_aliases == ex_aliases
                        && merged_context == ex.context
                        && merged_count == ex.count
                        && merged_enabled == ex.enabled;

                    if unchanged {
                        continue;
                    }

                    current_rev = current_rev.saturating_add(1);
                    let aliases_json =
                        serde_json::to_string(&merged_aliases).unwrap_or_else(|_| "[]".into());
                    tx.execute(
                        "UPDATE gateway_vocabulary
                         SET term = ?2, kind = ?3, aliases_json = ?4, context = ?5,
                             count = ?6, enabled = ?7, updated_at_ms = ?8, revision = ?9, updated_by = ?10
                         WHERE normalized = ?1",
                        params![
                            normalized,
                            merged_term,
                            merged_kind.as_str(),
                            aliases_json,
                            merged_context,
                            merged_count,
                            i64::from(merged_enabled),
                            merged_updated_at,
                            current_rev,
                            device_id,
                        ],
                    )
                    .map_err(|_| "vocab_db_write_failed")?;
                    upserted += 1;
                }
            }
        }

        if upserted > 0 {
            tx.execute(
                "UPDATE gateway_meta SET revision = ?1 WHERE id = 1",
                [current_rev],
            )
            .map_err(|_| "vocab_db_write_failed")?;
        }

        let response = Self::read_delta(&tx, req.since_revision.max(0), upserted)?;
        tx.commit().map_err(|_| "vocab_db_commit_failed")?;
        Ok(response)
    }

    /// Select active, prompt-safe vocabulary terms ordered by importance (`confirmed` >
    /// `custom` > `liked` > `frequent`, then `count DESC`, `updated_at_ms DESC`),
    /// merged with optional per-request `hint_terms`.
    pub fn select_prompt_terms(&self, hint_terms: &[String], max_terms: usize) -> Vec<String> {
        let mut result = Vec::with_capacity(max_terms);
        let mut seen_lower = std::collections::HashSet::with_capacity(max_terms);

        let mut push_term = |candidate: &str| -> bool {
            if result.len() >= max_terms {
                return true;
            }
            if let Some(clean) = sanitize_prompt_term(candidate) {
                let lower = clean.to_lowercase();
                if seen_lower.insert(lower) {
                    result.push(clean);
                }
            }
            result.len() >= max_terms
        };

        if let Ok(conn) = self.conn.lock() {
            for hint in hint_terms {
                if let Some(hint) = allowed_hint(&conn, hint) {
                    if push_term(&hint) {
                        return result;
                    }
                }
            }
            if let Ok(mut stmt) = conn.prepare(
                "SELECT term FROM gateway_vocabulary
                 WHERE enabled = 1
                 ORDER BY CASE kind
                     WHEN 'confirmed' THEN 4
                     WHEN 'custom' THEN 3
                     WHEN 'liked' THEN 2
                     ELSE 1
                 END DESC, count DESC, updated_at_ms DESC
                 LIMIT ?1",
            ) {
                if let Ok(rows) = stmt.query_map([max_terms as i64 * 2], |r| r.get::<_, String>(0))
                {
                    for term in rows.flatten() {
                        if push_term(&term) {
                            break;
                        }
                    }
                }
            }
        }

        result
    }

    /// Limit cleanup vocabulary to terms supported by the recognized text.
    pub fn select_cleanup_terms(
        &self,
        raw: &str,
        hint_terms: &[String],
        max_terms: usize,
    ) -> Vec<String> {
        let Ok(conn) = self.conn.lock() else {
            return Vec::new();
        };
        let raw = raw.to_lowercase();
        let mut seen = std::collections::HashSet::new();
        let mut terms = Vec::new();
        let mut push_term = |term: String| {
            if terms.len() < max_terms && seen.insert(term.to_lowercase()) {
                terms.push(term);
            }
            terms.len() >= max_terms
        };
        if let Ok(mut stmt) = conn.prepare(
            "SELECT term, aliases_json, context FROM gateway_vocabulary
             WHERE enabled = 1 AND kind IN ('confirmed', 'custom')
             ORDER BY kind ASC, count DESC, updated_at_ms DESC, normalized ASC",
        ) {
            if let Ok(rows) = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                ))
            }) {
                for (term, aliases, context) in rows.flatten() {
                    let Some(term) = sanitize_prompt_term(&term) else {
                        continue;
                    };
                    let context_matches = context
                        .as_deref()
                        .is_none_or(|ctx| mentions_term(&raw, ctx));
                    let aliases: Vec<String> = serde_json::from_str(&aliases).unwrap_or_default();
                    let matched = mentions_term(&raw, &term)
                        || (context_matches
                            && aliases.iter().any(|alias| mentions_term(&raw, alias)));
                    if matched && push_term(term) {
                        return terms;
                    }
                }
            }
        }
        for hint in hint_terms {
            if let Some(hint) = allowed_hint(&conn, hint) {
                if mentions_term(&raw, &hint) && push_term(hint) {
                    break;
                }
            }
        }
        terms
    }

    fn read_delta(
        conn: &Connection,
        since_revision: i64,
        upserted: u32,
    ) -> Result<VocabularySyncResponse, &'static str> {
        let revision: i64 = conn
            .query_row("SELECT revision FROM gateway_meta WHERE id = 1", [], |r| {
                r.get(0)
            })
            .map_err(|_| "vocab_db_read_failed")?;
        let total_active: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM gateway_vocabulary WHERE enabled = 1",
                [],
                |r| r.get(0),
            )
            .map_err(|_| "vocab_db_read_failed")?;

        let mut stmt = conn
            .prepare(
                "SELECT term, kind, aliases_json, context, count, enabled, updated_at_ms, revision
                 FROM gateway_vocabulary
                 WHERE revision > ?1
                 ORDER BY revision ASC",
            )
            .map_err(|_| "vocab_db_read_failed")?;

        let rows = stmt
            .query_map([since_revision], |r| {
                let aliases_json: String = r.get(2)?;
                let aliases: Vec<String> = serde_json::from_str(&aliases_json).unwrap_or_default();
                Ok(VocabularySyncEntry {
                    term: r.get(0)?,
                    kind: VocabularyKind::parse_kind(&r.get::<_, String>(1)?),
                    aliases,
                    context: r.get(3)?,
                    count: r.get::<_, i64>(4)?.clamp(1, i64::from(u32::MAX)) as u32,
                    enabled: r.get::<_, i64>(5)? != 0,
                    updated_at_ms: r.get(6)?,
                    revision: r.get(7)?,
                })
            })
            .map_err(|_| "vocab_db_read_failed")?;

        let entries = rows
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| "vocab_db_read_failed")?;

        Ok(VocabularySyncResponse {
            revision,
            total_active: total_active.clamp(0, i64::from(u32::MAX)) as u32,
            upserted,
            entries,
        })
    }
}

fn allowed_hint(conn: &Connection, raw: &str) -> Option<String> {
    let hint = sanitize_prompt_term(raw)?;
    let enabled = conn
        .query_row(
            "SELECT enabled FROM gateway_vocabulary WHERE normalized = ?1",
            [hint.to_lowercase()],
            |row| row.get::<_, bool>(0),
        )
        .optional()
        .ok()?;
    (enabled != Some(false)).then_some(hint)
}

fn mentions_term(lowered_text: &str, term: &str) -> bool {
    if term.is_empty() {
        return false;
    }
    let term = term.to_lowercase();
    let token_char = |ch: char| {
        ch == '_'
            || (ch.is_alphanumeric()
                && !matches!(ch, '\u{3040}'..='\u{30ff}' | '\u{3400}'..='\u{9fff}' | '\u{ac00}'..='\u{d7ff}' | '\u{20000}'..='\u{323af}'))
    };
    let check_left = term.starts_with(token_char);
    let check_right = term.ends_with(token_char);
    lowered_text.match_indices(&term).any(|(start, matched)| {
        let end = start + matched.len();
        (!check_left || !lowered_text[..start].ends_with(token_char))
            && (!check_right || !lowered_text[end..].starts_with(token_char))
    })
}

pub fn sanitize_prompt_term(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let count = trimmed.chars().count();
    if count == 0
        || count > 64
        || trimmed
            .chars()
            .any(|c| c.is_control() || matches!(c, '<' | '>' | '\r' | '\n' | '\0'))
    {
        return None;
    }
    Some(trimmed.to_string())
}

fn sanitize_entry(
    mut entry: VocabularySyncEntry,
    fallback_now_ms: i64,
) -> Option<VocabularySyncEntry> {
    entry.term = sanitize_prompt_term(&entry.term)?;
    entry.aliases = entry
        .aliases
        .into_iter()
        .filter_map(|alias| sanitize_prompt_term(&alias))
        .filter(|alias| !alias.eq_ignore_ascii_case(&entry.term))
        .fold(Vec::new(), |mut acc, alias| {
            if acc.len() < MAX_ALIASES
                && !acc
                    .iter()
                    .any(|existing| existing.eq_ignore_ascii_case(&alias))
            {
                acc.push(alias);
            }
            acc
        });
    entry.context = entry
        .context
        .and_then(|ctx| sanitize_prompt_term(&ctx))
        .filter(|ctx| (2..=24).contains(&ctx.chars().count()));
    entry.count = entry.count.max(1);
    if entry.updated_at_ms <= 0 {
        entry.updated_at_ms = fallback_now_ms;
    }
    Some(entry)
}

fn merge_aliases(existing: &[String], incoming: &[String]) -> Vec<String> {
    let mut merged = Vec::new();
    for alias in existing.iter().chain(incoming.iter()) {
        if merged.len() >= MAX_ALIASES {
            break;
        }
        if !merged
            .iter()
            .any(|item: &String| item.eq_ignore_ascii_case(alias))
        {
            merged.push(alias.clone());
        }
    }
    merged
}

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sync_wire(store: &VocabularyStore, device: &str, payload: &str) -> VocabularySyncResponse {
        store
            .sync(device, serde_json::from_str(payload).unwrap())
            .unwrap()
    }

    #[test]
    fn legacy_refresh_cannot_publish_an_existing_tombstone_or_send_it_as_a_hint() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(SCHEMA).unwrap();
        conn.execute_batch(
            "UPDATE gateway_meta SET revision = 7;
             INSERT INTO gateway_vocabulary
                 (normalized, term, kind, enabled, updated_at_ms, revision)
             VALUES ('alpha', 'Alpha', 'frequent', 0, 200, 7);",
        )
        .unwrap();
        let store = VocabularyStore::init_connection(conn).unwrap();

        // The wire format and on-disk tombstone are both from an older version.
        let refresh = sync_wire(
            &store,
            "old-laptop",
            r#"{"since_revision":6,"entries":[{
                "term":"ALPHA","kind":"confirmed","enabled":true,"updated_at_ms":400,"count":10
            }]}"#,
        );
        assert_eq!(refresh.upserted, 0);
        assert_eq!((refresh.revision, refresh.total_active), (7, 0));
        assert_eq!(refresh.entries.len(), 1);
        assert!(!refresh.entries[0].enabled);
        assert_eq!(refresh.entries[0].updated_at_ms, 200);
        assert_eq!(
            store.select_prompt_terms(&["ALPHA".into(), "LocalOverride".into()], 4),
            ["LocalOverride"]
        );
    }

    #[test]
    fn explicit_enable_uses_the_observed_disable_revision_once() {
        let store = VocabularyStore::open_in_memory().unwrap();
        sync_wire(
            &store,
            "desktop",
            r#"{"entries":[{"term":"Alpha","updated_at_ms":100}]}"#,
        );
        let disabled = sync_wire(
            &store,
            "desktop",
            r#"{"entries":[
            {"term":"Alpha","enabled":false,"updated_at_ms":200}
        ]}"#,
        );
        assert_eq!((disabled.revision, disabled.total_active), (2, 0));
        let laptop_pull = store.list_since(1).unwrap();
        assert_eq!(laptop_pull.entries[0].revision, 2);
        assert!(!laptop_pull.entries[0].enabled);

        let enable = r#"{"since_revision":2,"entries":[
            {"term":"ALPHA","kind":"custom","enabled":true,"updated_at_ms":150,"revision":2}
        ]}"#;
        let enabled = sync_wire(&store, "laptop", enable);
        assert_eq!((enabled.revision, enabled.total_active), (3, 1));
        assert_eq!(enabled.entries[0].term, "ALPHA");

        let duplicate = sync_wire(&store, "laptop", enable);
        assert_eq!((duplicate.revision, duplicate.upserted), (3, 0));
        let disabled_again = sync_wire(
            &store,
            "desktop",
            r#"{"entries":[
            {"term":"ALPHA","enabled":false,"updated_at_ms":300}
        ]}"#,
        );
        assert_eq!(
            (disabled_again.revision, disabled_again.total_active),
            (4, 0)
        );
        let replay = sync_wire(&store, "laptop", enable);
        assert_eq!(
            (replay.revision, replay.total_active, replay.upserted),
            (4, 0, 0)
        );
        assert!(!replay.entries[0].enabled);
    }

    #[test]
    fn cleanup_uses_only_terms_present_in_the_transcript() {
        let store = VocabularyStore::open_in_memory().unwrap();
        sync_wire(
            &store,
            "desktop",
            r#"{"entries":[
            {"term":"OpenAI","kind":"confirmed","aliases":["Open A I"],"context":"project"},
            {"term":"React","kind":"custom"},
            {"term":"RISC-V","kind":"custom"},
            {"term":"PrivateName","kind":"custom","enabled":false},
            {"term":"太极","kind":"custom"}
        ]}"#,
        );
        assert_eq!(
            store.select_cleanup_terms(
                "Project Open A I, graceful reactions, PrivateName 和太极。LocalHint",
                &["PrivateName".into(), "LocalHint".into(), "Unrelated".into()],
                8,
            ),
            ["OpenAI", "太极", "LocalHint"]
        );
        assert!(store
            .select_cleanup_terms("Open A I alone", &[], 8)
            .is_empty());
    }

    #[test]
    fn sync_deduplicates_merges_across_devices_and_supports_incremental_pull() {
        let store = VocabularyStore::open_in_memory().unwrap();

        // Desktop pushes frequent + confirmed technical terms
        let desktop_res = store
            .sync(
                "desktop",
                VocabularySyncRequest {
                    since_revision: 0,
                    entries: vec![
                        VocabularySyncEntry {
                            term: "claude code".into(),
                            kind: VocabularyKind::Frequent,
                            aliases: vec![],
                            context: None,
                            count: 5,
                            enabled: true,
                            updated_at_ms: 1_000,
                            revision: 0,
                        },
                        VocabularySyncEntry {
                            term: "SenseVoiceSmall".into(),
                            kind: VocabularyKind::Liked,
                            aliases: vec![],
                            context: None,
                            count: 3,
                            enabled: true,
                            updated_at_ms: 1_000,
                            revision: 0,
                        },
                    ],
                },
            )
            .unwrap();
        assert_eq!(desktop_res.revision, 2);
        assert_eq!(desktop_res.total_active, 2);

        // Laptop pulls from revision 0 -> receives Desktop's 2 terms
        let laptop_pull = store.list_since(0).unwrap();
        assert_eq!(laptop_pull.entries.len(), 2);

        // Laptop promotes "Claude Code" to Confirmed with canonical casing and alias
        let laptop_sync = store
            .sync(
                "laptop",
                VocabularySyncRequest {
                    since_revision: laptop_pull.revision,
                    entries: vec![VocabularySyncEntry {
                        term: "Claude Code".into(),
                        kind: VocabularyKind::Confirmed,
                        aliases: vec!["克劳德 Code".into()],
                        context: Some("终端".into()),
                        count: 2,
                        enabled: true,
                        updated_at_ms: 2_000,
                        revision: 0,
                    }],
                },
            )
            .unwrap();
        assert_eq!(laptop_sync.revision, 3);
        assert_eq!(laptop_sync.total_active, 2);
        assert_eq!(laptop_sync.entries.len(), 1);
        assert_eq!(laptop_sync.entries[0].term, "Claude Code");
        assert_eq!(laptop_sync.entries[0].kind, VocabularyKind::Confirmed);
        assert_eq!(laptop_sync.entries[0].count, 5); // preserved higher count!
        assert_eq!(laptop_sync.entries[0].aliases, vec!["克劳德 Code"]);

        // Desktop incremental pull since revision 2 receives ONLY the updated entry
        let desktop_delta = store.list_since(2).unwrap();
        assert_eq!(desktop_delta.entries.len(), 1);
        assert_eq!(desktop_delta.entries[0].term, "Claude Code");

        // Prompt selector puts Confirmed before Liked and strips unsafe chars
        let prompt_terms = store.select_prompt_terms(&["Tauri".into(), "bad<script>".into()], 16);
        assert_eq!(
            prompt_terms,
            vec!["Tauri", "Claude Code", "SenseVoiceSmall"]
        );
    }
}
