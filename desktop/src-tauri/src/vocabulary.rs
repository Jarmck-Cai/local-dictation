//! Local-only, explicitly reviewed vocabulary learning. No audio or network access.
#[path = "vocabulary_collected_core.rs"]
mod collected_core;
#[path = "vocabulary_collected_runtime.rs"]
mod collected_runtime;
#[path = "vocabulary_collected_store.rs"]
mod collected_store;
#[cfg(test)]
#[path = "vocabulary_collected_tests.rs"]
mod collected_tests;
#[path = "vocabulary_core.rs"]
mod core;
#[path = "vocabulary_store.rs"]
mod store;

use crate::managers::history::HistoryEntry;
use rusqlite::Connection;
use serde::Serialize;
use std::sync::Mutex;
use std::time::Duration;
use tauri::{AppHandle, Emitter};

/// Match the history writer: vocabulary work already runs off the paste path.
pub(crate) const HISTORY_BUSY_TIMEOUT: Duration = Duration::from_secs(2);
static HISTORY_DB_LOCK: Mutex<()> = Mutex::new(());
thread_local! {
    static LAST_SQLITE_DIAG: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

pub(crate) fn sqlite_error_diag(error: &rusqlite::Error) -> String {
    match error {
        rusqlite::Error::SqliteFailure(failure, _) => {
            format!(
                "sqlite_failure code={:?} extended={}",
                failure.code, failure.extended_code
            )
        }
        rusqlite::Error::SqliteSingleThreadedMode => "sqlite_single_threaded".into(),
        rusqlite::Error::FromSqlConversionFailure(_, _, _) => "sqlite_from_sql_conversion".into(),
        rusqlite::Error::IntegralValueOutOfRange(_, _) => "sqlite_integral_out_of_range".into(),
        rusqlite::Error::Utf8Error(_) => "sqlite_utf8".into(),
        rusqlite::Error::InvalidParameterName(_) => "sqlite_invalid_parameter_name".into(),
        rusqlite::Error::InvalidPath(_) => "sqlite_invalid_path".into(),
        rusqlite::Error::ExecuteReturnedResults => "sqlite_execute_returned_results".into(),
        rusqlite::Error::QueryReturnedNoRows => "sqlite_query_returned_no_rows".into(),
        rusqlite::Error::InvalidColumnIndex(_) => "sqlite_invalid_column_index".into(),
        rusqlite::Error::InvalidColumnName(_) => "sqlite_invalid_column_name".into(),
        rusqlite::Error::InvalidColumnType(_, _, _) => "sqlite_invalid_column_type".into(),
        _ => "sqlite_other".into(),
    }
}

pub(crate) fn record_sqlite_diag(error: &rusqlite::Error) {
    LAST_SQLITE_DIAG.with(|slot| *slot.borrow_mut() = Some(sqlite_error_diag(error)));
}

pub(crate) fn take_sqlite_diag() -> Option<String> {
    LAST_SQLITE_DIAG.with(|slot| slot.borrow_mut().take())
}

pub(crate) fn configure_history_connection(connection: &Connection) -> rusqlite::Result<()> {
    connection.busy_timeout(HISTORY_BUSY_TIMEOUT)?;
    // WAL lets history reads proceed while collected-term writers wait briefly
    // instead of colliding on a rollback journal. Existing DELETE databases
    // convert in place and remain readable by SQLite clients.
    connection.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;")?;
    Ok(())
}

/// WAL deferred transactions take a read snapshot first; a later write then
/// returns SQLITE_BUSY_SNAPSHOT immediately and ignores busy_timeout. Immediate
/// transactions wait for the writer lock up to HISTORY_BUSY_TIMEOUT.
pub(crate) fn begin_history_write(
    connection: &mut Connection,
) -> rusqlite::Result<rusqlite::Transaction<'_>> {
    connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
}

pub(crate) const SCHEMA: &str = store::SCHEMA;
pub(crate) const MANAGEMENT_SCHEMA: &str = store::MANAGEMENT_SCHEMA;
pub(crate) const COLLECTED_SCHEMA: &str = collected_store::SCHEMA;
pub use collected_runtime::schedule_collected_terms_refresh;

// A fresh application process starts empty. No transcript body is retained.
static RECENT_CORRECTIONS: Mutex<core::RecentCorrections> = Mutex::new(core::RecentCorrections {
    hits: Vec::new(),
    recorded_at_ms: None,
});

#[derive(Clone, Debug, Serialize, specta::Type)]
pub struct VocabularyCorrectionHit {
    pub term_id: i64,
    pub term: String,
    pub from: String,
    pub count: u32,
}

#[derive(Clone, Debug, Serialize, specta::Type)]
pub struct VocabularyCorrectionSnapshot {
    pub recorded_at_ms: Option<u64>,
    pub hits: Vec<VocabularyCorrectionHit>,
}

fn correction_snapshot(recent: &core::RecentCorrections) -> VocabularyCorrectionSnapshot {
    VocabularyCorrectionSnapshot {
        recorded_at_ms: recent.recorded_at_ms,
        hits: recent
            .hits
            .iter()
            .map(|hit| VocabularyCorrectionHit {
                term_id: hit.term_id,
                term: hit.term.clone(),
                from: hit.from.clone(),
                count: hit.count,
            })
            .collect(),
    }
}

#[derive(Clone, Debug, Serialize, specta::Type)]
pub struct VocabularyCandidate {
    pub id: i64,
    pub term: String,
    pub replacement_from: Option<String>,
    pub context: Option<String>,
    pub source: String,
    pub occurrences: u32,
}

#[derive(Clone, Debug, Serialize, specta::Type)]
pub struct VocabularyTerm {
    pub id: i64,
    pub term: String,
    pub aliases: Vec<String>,
    pub context: Option<String>,
    pub enabled: bool,
}

#[derive(Clone, Debug, Serialize, specta::Type)]
pub struct VocabularyView {
    pub candidates: Vec<VocabularyCandidate>,
    pub entries: Vec<VocabularyTerm>,
}

impl From<store::View> for VocabularyView {
    fn from(value: store::View) -> Self {
        Self {
            candidates: value
                .candidates
                .into_iter()
                .filter(|candidate| candidate.proposal.source != "transcript")
                .map(|candidate| VocabularyCandidate {
                    id: candidate.id,
                    term: candidate.proposal.term,
                    replacement_from: candidate.proposal.replacement_from,
                    context: candidate.proposal.context,
                    source: candidate.proposal.source,
                    occurrences: candidate.proposal.occurrences,
                })
                .collect(),
            entries: value
                .entries
                .into_iter()
                .map(|entry| VocabularyTerm {
                    id: entry.id,
                    term: entry.rule.term,
                    aliases: entry.rule.aliases,
                    context: entry.rule.context,
                    enabled: entry.enabled,
                })
                .collect(),
        }
    }
}

fn with_connection<T>(
    app: &AppHandle,
    operation: impl FnOnce(&mut Connection) -> store::Result<T>,
) -> Result<T, String> {
    let _guard = HISTORY_DB_LOCK
        .lock()
        .map_err(|_| "vocabulary_storage_unavailable".to_owned())?;
    let path = crate::portable::app_data_dir(app)
        .map_err(|_| "vocabulary_storage_unavailable".to_owned())?
        .join("history.db");
    let mut connection = Connection::open(path).map_err(|error| {
        record_sqlite_diag(&error);
        "vocabulary_storage_unavailable".to_owned()
    })?;
    configure_history_connection(&connection).map_err(|error| {
        record_sqlite_diag(&error);
        "vocabulary_storage_unavailable".to_owned()
    })?;
    operation(&mut connection).map_err(|code| {
        take_sqlite_diag()
            .map(|diag| format!("{code} {diag}"))
            .unwrap_or_else(|| code.to_owned())
    })
}

async fn command(
    app: AppHandle,
    operation: impl FnOnce(&mut Connection) -> store::Result<()> + Send + 'static,
    changed: bool,
) -> Result<VocabularyView, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let view = with_connection(&app, |connection| {
            operation(connection)?;
            store::reviewable_view(connection)
        })?;
        if changed {
            let _ = app.emit("vocabulary-updated", ());
        }
        Ok(view.into())
    })
    .await
    .map_err(|_| "vocabulary_unavailable".to_owned())?
}

#[tauri::command]
#[specta::specta]
pub async fn get_vocabulary(app: AppHandle) -> Result<VocabularyView, String> {
    command(app, |_| Ok(()), false).await
}

#[tauri::command]
#[specta::specta]
pub async fn review_vocabulary_candidate(
    app: AppHandle,
    id: i64,
    accept: bool,
) -> Result<VocabularyView, String> {
    let sync_app = app.clone();
    command(
        app,
        move |connection| {
            store::review(connection, id, accept)?;
            if accept {
                let term = vocabulary_term_for_intent(
                    connection,
                    "SELECT term FROM vocabulary_candidates WHERE id=?1",
                    id,
                )?;
                crate::cloud_gateway::note_vocabulary_enable(&sync_app, &term, true);
            }
            Ok(())
        },
        true,
    )
    .await
}

#[tauri::command]
#[specta::specta]
pub async fn delete_learned_term(app: AppHandle, id: i64) -> Result<VocabularyView, String> {
    let sync_app = app.clone();
    command(
        app,
        move |connection| {
            let term = vocabulary_term_for_intent(
                connection,
                "SELECT term FROM vocabulary_terms WHERE id=?1",
                id,
            )?;
            store::delete_term(connection, id)?;
            crate::cloud_gateway::note_vocabulary_enable(&sync_app, &term, false);
            Ok(())
        },
        true,
    )
    .await
}

#[tauri::command]
#[specta::specta]
pub async fn update_learned_term(
    app: AppHandle,
    id: i64,
    term: String,
    aliases: Vec<String>,
    context: Option<String>,
) -> Result<VocabularyView, String> {
    command(
        app,
        move |connection| store::update_term(connection, id, &term, &aliases, context.as_deref()),
        true,
    )
    .await
}

#[tauri::command]
#[specta::specta]
pub async fn set_learned_term_enabled(
    app: AppHandle,
    id: i64,
    enabled: bool,
) -> Result<VocabularyView, String> {
    let sync_app = app.clone();
    command(
        app,
        move |connection| {
            store::set_enabled(connection, id, enabled)?;
            let term = vocabulary_term_for_intent(
                connection,
                "SELECT term FROM vocabulary_terms WHERE id=?1",
                id,
            )?;
            crate::cloud_gateway::note_vocabulary_enable(&sync_app, &term, enabled);
            Ok(())
        },
        true,
    )
    .await
}

#[tauri::command]
#[specta::specta]
pub fn get_vocabulary_correction_snapshot() -> Result<VocabularyCorrectionSnapshot, String> {
    let recent = RECENT_CORRECTIONS
        .lock()
        .map_err(|_| "vocabulary_unavailable".to_owned())?;
    Ok(correction_snapshot(&recent))
}

/// Clear at the start of a dictation, including attempts that never reach ASR.
pub fn clear_recent_corrections(app: &AppHandle) {
    if let Ok(mut recent) = RECENT_CORRECTIONS.lock() {
        *recent = core::RecentCorrections::default();
        let snapshot = correction_snapshot(&recent);
        drop(recent);
        let _ = app.emit("vocabulary-correction-updated", snapshot);
    }
}

#[tauri::command]
#[specta::specta]
pub async fn submit_correction_sample(
    app: AppHandle,
    history_id: i64,
    corrected_text: String,
) -> Result<VocabularyView, String> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs().min(i64::MAX as u64) as i64);
    command(
        app,
        move |connection| store::submit(connection, history_id, &corrected_text, now),
        true,
    )
    .await
}

/// Called after history save, off the input delivery path. Re-observation is idempotent.
pub fn observe_transcript(app: &AppHandle, entry: &HistoryEntry) -> Result<(), String> {
    let changed = with_connection(app, |connection| {
        collected_store::observe_snapshot(connection, entry.id, &entry.transcription_text)
    })?;
    if changed {
        let _ = app.emit("collected-terms-updated", ());
    }
    Ok(())
}

#[derive(Clone, Debug, Serialize, specta::Type)]
pub struct CollectedTerm {
    pub id: i64,
    pub term: String,
    pub record_count: u32,
    pub last_seen: Option<i64>,
    pub liked: bool,
    pub deleted: bool,
}

#[derive(Clone, Debug, Serialize, specta::Type)]
pub struct CollectedTermsPage {
    pub entries: Vec<CollectedTerm>,
    pub total: u32,
    pub offset: u32,
    pub limit: u32,
}

#[tauri::command]
#[specta::specta]
pub async fn get_collected_terms(
    app: AppHandle,
    query: Option<String>,
    filter: Option<String>,
    offset: Option<u32>,
    limit: Option<u32>,
) -> Result<CollectedTermsPage, String> {
    // A read returns the current snapshot; reconciliation remains off the input path.
    schedule_collected_terms_refresh(&app);
    tauri::async_runtime::spawn_blocking(move || {
        let page = with_connection(&app, |db| {
            collected_store::page(db, query.as_deref(), filter.as_deref(), offset, limit)
        })?;
        Ok(CollectedTermsPage {
            entries: page
                .entries
                .into_iter()
                .map(|term| CollectedTerm {
                    id: term.id,
                    term: term.term,
                    record_count: term.record_count,
                    last_seen: term.last_seen,
                    liked: term.liked,
                    deleted: term.deleted,
                })
                .collect(),
            total: page.total,
            offset: page.offset,
            limit: page.limit,
        })
    })
    .await
    .map_err(|_| "collected_terms_unavailable".to_owned())?
}

async fn collected_mutation(
    app: AppHandle,
    operation: impl FnOnce(&mut Connection) -> store::Result<()> + Send + 'static,
) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        with_connection(&app, operation)?;
        let _ = app.emit("collected-terms-updated", ());
        Ok(())
    })
    .await
    .map_err(|_| "collected_terms_unavailable".to_owned())?
}

#[tauri::command]
#[specta::specta]
pub async fn set_collected_term_liked(app: AppHandle, id: i64, liked: bool) -> Result<(), String> {
    collected_mutation(app, move |db| collected_store::set_liked(db, id, liked)).await
}

#[tauri::command]
#[specta::specta]
pub async fn set_collected_term_deleted(
    app: AppHandle,
    id: i64,
    deleted: bool,
) -> Result<(), String> {
    let sync_app = app.clone();
    collected_mutation(app, move |db| {
        collected_store::set_deleted(db, id, deleted)?;
        let term =
            vocabulary_term_for_intent(db, "SELECT term FROM collected_terms WHERE id=?1", id)?;
        crate::cloud_gateway::note_vocabulary_enable(&sync_app, &term, !deleted);
        Ok(())
    })
    .await
}

fn vocabulary_term_for_intent(
    connection: &Connection,
    sql: &str,
    id: i64,
) -> store::Result<String> {
    connection
        .query_row(sql, [id], |row| row.get(0))
        .map_err(|err| match err {
            rusqlite::Error::QueryReturnedNoRows => "vocabulary_term_missing",
            _ => "vocabulary_storage_unavailable",
        })
}

fn confirmed_rules(app: &AppHandle) -> Vec<core::Rule> {
    let disabled = crate::cloud_gateway::disabled_vocabulary_terms(app);
    with_connection(app, |connection| {
        let transaction = connection
            .transaction()
            .map_err(|_| "vocabulary_storage_unavailable")?;
        let rules = store::active_terms(&transaction)?
            .into_iter()
            .map(|term| term.rule)
            .filter(|rule| !disabled.contains(&rule.term.to_lowercase()))
            .collect();
        transaction
            .commit()
            .map_err(|_| "vocabulary_storage_unavailable")?;
        Ok(rules)
    })
    .unwrap_or_default()
}

/// Apply only confirmed, nonambiguous aliases to the original text, once.
/// A storage failure preserves the complete local transcript.
pub fn apply_confirmed(app: &AppHandle, raw: &str) -> String {
    let result = core::apply_rules_with_hits(raw, &confirmed_rules(app));
    // Replacing the snapshot even for no hits prevents stale corrections from
    // being attributed to a later dictation. Storage failure follows this path too.
    if let Ok(mut recent) = RECENT_CORRECTIONS.lock() {
        recent.record(result.hits);
        let snapshot = correction_snapshot(&recent);
        drop(recent);
        let _ = app.emit("vocabulary-correction-updated", snapshot);
    }
    result.text
}

/// Return only confirmed vocabulary matching this transcript or a contextual alias.
pub fn relevant_terms(app: &AppHandle, raw: &str) -> Vec<String> {
    core::relevant_terms(raw, &confirmed_rules(app))
}

#[derive(Default)]
pub(crate) struct LocalSyncVocabularySnapshot {
    pub confirmed: Vec<VocabularyTerm>,
    pub liked_terms: Vec<(String, u32)>,
    pub frequent_tech_terms: Vec<(String, u32)>,
    pub deleted_terms: Vec<String>,
}

pub(crate) fn export_sync_snapshot(app: &AppHandle) -> Result<LocalSyncVocabularySnapshot, String> {
    with_connection(app, sync_snapshot)
}

fn sync_snapshot(conn: &mut Connection) -> store::Result<LocalSyncVocabularySnapshot> {
    let transaction = conn
        .transaction()
        .map_err(|_| "vocabulary_storage_unavailable")?;
    let confirmed = store::terms(&transaction)?
        .into_iter()
        .map(|entry| VocabularyTerm {
            id: entry.id,
            term: entry.rule.term,
            aliases: entry.rule.aliases,
            context: entry.rule.context,
            enabled: entry.enabled,
        })
        .collect();

    let mut liked_terms = Vec::new();
    let mut frequent_tech_terms = Vec::new();
    let mut deleted_terms = Vec::new();

    {
        let mut stmt = transaction
            .prepare(
                "WITH counts AS (
                 SELECT term_id, COUNT(*) AS record_count
                 FROM collected_term_observations
                 GROUP BY term_id
             )
             SELECT t.term, COALESCE(c.record_count, 0) AS cnt, t.liked, t.deleted
             FROM collected_terms t
             LEFT JOIN counts c ON c.term_id = t.id
             ORDER BY cnt DESC, t.id DESC
             LIMIT 600",
            )
            .map_err(|_| "vocabulary_storage_unavailable")?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?.clamp(0, i64::from(u32::MAX)) as u32,
                    r.get::<_, bool>(2)?,
                    r.get::<_, bool>(3)?,
                ))
            })
            .map_err(|_| "vocabulary_storage_unavailable")?;
        for row in rows {
            let (term, count, liked, deleted) =
                row.map_err(|_| "vocabulary_storage_unavailable")?;
            if deleted {
                deleted_terms.push(term);
            } else if liked {
                liked_terms.push((term, count.max(1)));
            } else if count >= 2 && term.chars().any(|c| c.is_ascii_alphabetic()) {
                frequent_tech_terms.push((term, count));
            }
        }
    }
    transaction
        .commit()
        .map_err(|_| "vocabulary_storage_unavailable")?;

    Ok(LocalSyncVocabularySnapshot {
        confirmed,
        liked_terms,
        frequent_tech_terms,
        deleted_terms,
    })
}

pub(crate) fn active_hint_terms(app: &AppHandle, max_terms: usize) -> Vec<String> {
    let mut out = Vec::new();
    for rule in confirmed_rules(app) {
        if out.len() >= max_terms {
            break;
        }
        if !out
            .iter()
            .any(|existing: &String| existing.eq_ignore_ascii_case(&rule.term))
        {
            out.push(rule.term);
        }
    }
    out
}

#[cfg(test)]
mod sync_tests {
    use super::*;

    #[test]
    fn a_collected_storage_failure_cannot_publish_a_partial_snapshot() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE transcription_history (id INTEGER PRIMARY KEY, transcription_text TEXT, post_processed_text TEXT, timestamp INTEGER);")
            .unwrap();
        conn.execute_batch(SCHEMA).unwrap();
        conn.execute_batch(MANAGEMENT_SCHEMA).unwrap();
        conn.execute(
            "INSERT INTO vocabulary_terms (term) VALUES ('ConfirmedWord')",
            [],
        )
        .unwrap();

        assert!(matches!(
            sync_snapshot(&mut conn),
            Err("vocabulary_storage_unavailable")
        ));

        conn.execute_batch(COLLECTED_SCHEMA).unwrap();
        let snapshot = sync_snapshot(&mut conn).unwrap();
        assert_eq!(snapshot.confirmed[0].term, "ConfirmedWord");
        assert!(snapshot.liked_terms.is_empty());
    }
}
