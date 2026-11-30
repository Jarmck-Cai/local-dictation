use crate::vocab::VocabularyStore;

const LIMIT_CENTS_ENV: &str = "GATEWAY_OPENAI_MONTHLY_BUDGET_CENTS";
const OPENING_CENTS_ENV: &str = "GATEWAY_OPENAI_MONTHLY_OPENING_CENTS";
const OPENING_MONTH_ENV: &str = "GATEWAY_OPENAI_MONTHLY_OPENING_MONTH";
const MAX_LIMIT_CENTS: i64 = 5_000;
const MICROS_PER_CENT: i64 = 10_000;
pub(crate) const EXHAUSTED: &str = "openai_monthly_budget_exhausted";

pub struct MonthlyBudget {
    limit_micros: i64,
    opening: Option<OpeningSpend>,
}

struct OpeningSpend {
    month: String,
    micros: i64,
}

impl MonthlyBudget {
    pub fn from_env() -> Result<Option<Self>, String> {
        let limit_cents = optional_env(LIMIT_CENTS_ENV)?;
        let opening_cents = optional_env(OPENING_CENTS_ENV)?;
        let opening_month = optional_env(OPENING_MONTH_ENV)?;
        Self::from_values(
            limit_cents.as_deref(),
            opening_cents.as_deref(),
            opening_month.as_deref(),
        )
    }

    pub(crate) fn from_values(
        limit_cents: Option<&str>,
        opening_cents: Option<&str>,
        opening_month: Option<&str>,
    ) -> Result<Option<Self>, String> {
        let Some(limit_cents) = limit_cents else {
            if opening_cents.is_some() || opening_month.is_some() {
                return Err(format!("opening spend requires {LIMIT_CENTS_ENV}"));
            }
            return Ok(None);
        };
        let limit_micros = parse_cents(limit_cents, MAX_LIMIT_CENTS)
            .ok_or_else(|| format!("{LIMIT_CENTS_ENV} must be between 0 and {MAX_LIMIT_CENTS}"))?;
        let opening = match (opening_cents, opening_month) {
            (None, None) => None,
            (Some(cents), Some(month)) => {
                if !valid_month(month) {
                    return Err(format!("{OPENING_MONTH_ENV} must be in YYYY-MM format"));
                }
                let micros = parse_cents(cents, i64::MAX / MICROS_PER_CENT)
                    .ok_or_else(|| format!("invalid {OPENING_CENTS_ENV}"))?;
                Some(OpeningSpend {
                    month: month.to_owned(),
                    micros,
                })
            }
            _ => {
                return Err(format!(
                    "{OPENING_CENTS_ENV} and {OPENING_MONTH_ENV} must be set together"
                ));
            }
        };
        Ok(Some(Self {
            limit_micros,
            opening,
        }))
    }

    pub fn apply_opening_spend(&self, store: &VocabularyStore) -> Result<(), &'static str> {
        if let Some(opening) = &self.opening {
            store.record_openai_monthly_opening(&opening.month, opening.micros)?;
        }
        Ok(())
    }

    pub fn reserve(&self, store: &VocabularyStore, micros: u64) -> Result<(), &'static str> {
        self.reserve_at(store, micros, "now")
    }

    fn reserve_at(
        &self,
        store: &VocabularyStore,
        micros: u64,
        utc_time: &str,
    ) -> Result<(), &'static str> {
        let micros = i64::try_from(micros).map_err(|_| EXHAUSTED)?;
        // The opening balance is monotonic and persists even when the request is declined.
        self.apply_opening_spend(store)?;
        if !store.reserve_openai_monthly_usage(utc_time, micros, self.limit_micros)? {
            return Err(EXHAUSTED);
        }
        Ok(())
    }
}

fn optional_env(name: &str) -> Result<Option<String>, String> {
    match std::env::var(name) {
        Ok(value) => Ok(Some(value)),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(_) => Err(format!("invalid {name}")),
    }
}

fn parse_cents(value: &str, max_cents: i64) -> Option<i64> {
    if !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let cents = value.parse::<i64>().ok()?;
    (cents <= max_cents).then(|| cents * MICROS_PER_CENT)
}

fn valid_month(value: &str) -> bool {
    let Some((year, month)) = value.split_once('-') else {
        return false;
    };
    year.len() == 4
        && year != "0000"
        && year.bytes().all(|byte| byte.is_ascii_digit())
        && matches!(month.as_bytes(), [b'0', b'1'..=b'9'] | [b'1', b'0'..=b'2'])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::Barrier;
    use std::time::{SystemTime, UNIX_EPOCH};

    const NOVEMBER: &str = "2026-11-30T12:34:56Z";

    fn budget(cents: &str) -> MonthlyBudget {
        MonthlyBudget::from_values(Some(cents), None, None)
            .unwrap()
            .expect("configured monthly budget")
    }

    fn budget_with_opening(cents: &str, opening: &str, month: &str) -> MonthlyBudget {
        MonthlyBudget::from_values(Some(cents), Some(opening), Some(month))
            .unwrap()
            .expect("configured monthly budget")
    }

    struct TestDatabase(PathBuf);

    impl TestDatabase {
        fn new() -> Self {
            let stamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            Self(std::env::temp_dir().join(format!(
                "qingshu-openai-monthly-{}-{stamp}.db",
                std::process::id()
            )))
        }

        fn open(&self) -> VocabularyStore {
            VocabularyStore::open(&self.0).unwrap()
        }
    }

    impl Drop for TestDatabase {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    #[test]
    fn validates_limit_and_opening_configuration() {
        assert!(MonthlyBudget::from_values(None, None, None)
            .unwrap()
            .is_none());
        for value in ["", "-1", "+1", "1.2", "5001", " 50"] {
            assert!(MonthlyBudget::from_values(Some(value), None, None).is_err());
        }
        for (limit, amount, month) in [
            (None, Some("1"), Some("2026-11")),
            (Some("5000"), Some("1"), None),
            (Some("5000"), None, Some("2026-11")),
            (Some("5000"), Some("-1"), Some("2026-11")),
            (Some("5000"), Some("922337203685478"), Some("2026-11")),
            (Some("5000"), Some("1"), Some("0000-11")),
            (Some("5000"), Some("1"), Some("2026-00")),
            (Some("5000"), Some("1"), Some("2026-2")),
            (Some("5000"), Some("1"), Some("2026-13")),
            (Some("5000"), Some("1"), Some("2026-11-01")),
        ] {
            assert!(MonthlyBudget::from_values(limit, amount, month).is_err());
        }
    }

    #[test]
    fn allows_exactly_fifty_dollars_in_microunits() {
        let store = VocabularyStore::open_in_memory().unwrap();
        let budget = budget("5000");
        assert_eq!(budget.reserve_at(&store, 49_999_999, NOVEMBER), Ok(()));
        assert_eq!(budget.reserve_at(&store, 1, NOVEMBER), Ok(()));
        assert_eq!(budget.reserve_at(&store, 1, NOVEMBER), Err(EXHAUSTED));
    }

    #[test]
    fn zero_budget_rejects_even_zero_cost_and_overflow_is_rejected() {
        let store = VocabularyStore::open_in_memory().unwrap();
        assert_eq!(budget("0").reserve(&store, 0), Err(EXHAUSTED));
        assert_eq!(budget("0").reserve(&store, 1), Err(EXHAUSTED));
        assert_eq!(budget("5000").reserve(&store, u64::MAX), Err(EXHAUSTED));
    }

    #[test]
    fn starts_a_new_row_at_utc_month_boundary_and_retains_prior_usage() {
        let store = VocabularyStore::open_in_memory().unwrap();
        let budget = budget("1");
        let december = "2026-12-31T23:59:59.999Z";
        let january = "2026-12-31T19:00:00-05:00";
        assert_eq!(budget.reserve_at(&store, 10_000, december), Ok(()));
        assert_eq!(budget.reserve_at(&store, 10_000, january), Ok(()));
        assert_eq!(budget.reserve_at(&store, 1, december), Err(EXHAUSTED));
        assert_eq!(budget.reserve_at(&store, 1, january), Err(EXHAUSTED));
    }

    #[test]
    fn persists_the_opening_floor_across_restarts_without_adding_it_twice() {
        let db = TestDatabase::new();
        let initial = budget_with_opening("5000", "2800", "2026-11");
        initial.apply_opening_spend(&db.open()).unwrap();
        initial.apply_opening_spend(&db.open()).unwrap();
        budget_with_opening("5000", "2700", "2026-11")
            .apply_opening_spend(&db.open())
            .unwrap();

        let reopened = db.open();
        let budget = budget("5000");
        assert_eq!(budget.reserve_at(&reopened, 22_000_000, NOVEMBER), Ok(()));
        assert_eq!(budget.reserve_at(&reopened, 1, NOVEMBER), Err(EXHAUSTED));
        assert_eq!(
            budget.reserve_at(&reopened, 50_000_000, "2026-12-01T00:00:00Z"),
            Ok(())
        );
    }

    #[test]
    fn reservation_uses_opening_floor_even_without_service_initialization() {
        let store = VocabularyStore::open_in_memory().unwrap();
        let opened = budget_with_opening("5000", "5100", "2026-11");
        assert_eq!(opened.reserve_at(&store, 1, NOVEMBER), Err(EXHAUSTED));
        assert_eq!(
            budget("5000").reserve_at(&store, 1, NOVEMBER),
            Err(EXHAUSTED)
        );
    }

    #[test]
    fn concurrent_connections_share_persistent_monthly_spend_but_keep_legacy_meter() {
        let db = TestDatabase::new();
        let first = db.open();
        let second = db.open();
        assert_eq!(
            first.reserve_asr_usage("openai_batch", 0, 100, 100),
            Ok(true)
        );

        let budget = budget("1");
        let barrier = Barrier::new(2);
        let reservations = std::thread::scope(|scope| {
            let a = scope.spawn(|| {
                barrier.wait();
                budget.reserve_at(&first, 6_000, NOVEMBER)
            });
            let b = scope.spawn(|| {
                barrier.wait();
                budget.reserve_at(&second, 6_000, NOVEMBER)
            });
            [a.join().unwrap(), b.join().unwrap()]
        });
        assert!(reservations.contains(&Ok(())));
        assert!(reservations.contains(&Err(EXHAUSTED)));
        drop((first, second));

        let reopened = db.open();
        assert_eq!(
            budget.reserve_at(&reopened, 4_001, NOVEMBER),
            Err(EXHAUSTED)
        );
        assert_eq!(budget.reserve_at(&reopened, 4_000, NOVEMBER), Ok(()));
        assert_eq!(
            reopened.reserve_asr_usage("openai_batch", 0, 1, 100),
            Ok(false)
        );
    }

    #[test]
    fn unavailable_month_denies_the_reservation() {
        let store = VocabularyStore::open_in_memory().unwrap();
        assert_eq!(
            budget("5000").reserve_at(&store, 1, "not-a-clock-value"),
            Err("openai_monthly_budget_store_unavailable")
        );
    }
}
