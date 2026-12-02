//! How much one tool call may download.
//!
//! A page reader driven by an agent reads whatever address it is given: a response of
//! any size, or a site that never ends, must not fill the memory of the machine. Each
//! response has a limit, and each tool call has a budget every engine draws from.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Environment variable setting the largest page read, in bytes once decompressed.
pub const RESPONSE_VARIABLE: &str = "DEEPCRAWL_MAX_RESPONSE_BYTES";
/// Environment variable setting how much one tool call may download, in bytes.
pub const TOTAL_VARIABLE: &str = "DEEPCRAWL_MAX_TOTAL_BYTES";
const DEFAULT_RESPONSE_BYTES: u64 = 10 * 1024 * 1024;
const DEFAULT_TOTAL_BYTES: u64 = 100 * 1024 * 1024;

tokio::task_local! {
    static CURRENT: Budget;
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum BudgetError {
    #[error(
        "the response is larger than the {} read at most ({RESPONSE_VARIABLE} or the limit of this kind of file)",
        megabytes(*.0)
    )]
    Response(u64),
    #[error("this call downloaded more than the {} one call may ({TOTAL_VARIABLE})", megabytes(*.0))]
    Total(u64),
    #[error("{0} is not a number of bytes above zero: \"{1}\"")]
    Setting(&'static str, String),
}

fn megabytes(bytes: u64) -> String {
    if bytes < 1024 * 1024 {
        format!("{bytes} bytes")
    } else {
        format!("{:.1} MiB", bytes as f64 / 1024.0 / 1024.0)
    }
}

/// The limits of this server, read once from the environment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub response: u64,
    pub total: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            response: DEFAULT_RESPONSE_BYTES,
            total: DEFAULT_TOTAL_BYTES,
        }
    }
}

impl Limits {
    pub fn from_environment() -> Result<Self, BudgetError> {
        let defaults = Self::default();
        Ok(Self {
            response: setting(RESPONSE_VARIABLE, std::env::var(RESPONSE_VARIABLE).ok())?
                .unwrap_or(defaults.response),
            total: setting(TOTAL_VARIABLE, std::env::var(TOTAL_VARIABLE).ok())?
                .unwrap_or(defaults.total),
        })
    }
}

/// A limit as the user wrote it. Unset or empty means the default; anything that is not
/// a number above zero is an error, so that a typo never lifts a limit.
fn setting(name: &'static str, raw: Option<String>) -> Result<Option<u64>, BudgetError> {
    match raw.as_deref().map(str::trim) {
        None | Some("") => Ok(None),
        Some(text) => match text.parse::<u64>() {
            Ok(bytes) if bytes > 0 => Ok(Some(bytes)),
            Ok(_) | Err(_) => Err(BudgetError::Setting(name, text.to_owned())),
        },
    }
}

/// What one tool call has downloaded so far, shared by everything that reads for it.
#[derive(Debug, Clone)]
pub struct Budget {
    limits: Limits,
    spent: Arc<AtomicU64>,
}

impl Budget {
    pub fn new(limits: Limits) -> Self {
        Self {
            limits,
            spent: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Runs a tool call with this budget: every read made by the call draws from it.
    pub async fn scope<T>(self, call: impl Future<Output = T>) -> T {
        CURRENT.scope(self, call).await
    }

    /// The budget of the tool call running here, or a fresh one with the default limits
    /// for a read made outside any call.
    pub fn current() -> Self {
        CURRENT
            .try_with(Clone::clone)
            .unwrap_or_else(|_| Self::new(Limits::default()))
    }

    /// The largest page this call reads.
    pub fn response_limit(&self) -> u64 {
        self.limits.response
    }

    /// Counts bytes that were downloaded; an error once the call went over its budget.
    pub fn spend(&self, bytes: u64) -> Result<(), BudgetError> {
        let spent = self.spent.fetch_add(bytes, Ordering::Relaxed) + bytes;
        if spent > self.limits.total {
            Err(BudgetError::Total(self.limits.total))
        } else {
            Ok(())
        }
    }

    pub fn exhausted(&self) -> bool {
        self.spent.load(Ordering::Relaxed) > self.limits.total
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_limit_is_a_number_of_bytes_above_zero() {
        assert_eq!(setting(RESPONSE_VARIABLE, None), Ok(None));
        assert_eq!(setting(RESPONSE_VARIABLE, Some("  ".to_owned())), Ok(None));
        assert_eq!(
            setting(RESPONSE_VARIABLE, Some(" 2048 ".to_owned())),
            Ok(Some(2048))
        );
        for wrong in ["0", "-5", "10MB", "unlimited"] {
            assert_eq!(
                setting(TOTAL_VARIABLE, Some(wrong.to_owned())),
                Err(BudgetError::Setting(TOTAL_VARIABLE, wrong.to_owned())),
                "{wrong} must be refused"
            );
        }
    }

    #[test]
    fn a_call_stops_once_it_went_over_its_budget() {
        let budget = Budget::new(Limits {
            response: 10,
            total: 100,
        });
        let shared = budget.clone();
        assert_eq!(budget.spend(60), Ok(()));
        assert_eq!(shared.spend(40), Ok(()));
        assert!(!budget.exhausted());
        assert_eq!(shared.spend(1), Err(BudgetError::Total(100)));
        assert!(budget.exhausted());
    }

    #[tokio::test]
    async fn every_read_of_a_call_draws_from_the_same_budget() {
        let limits = Limits {
            response: 10,
            total: 100,
        };
        let outcome = Budget::new(limits)
            .scope(async {
                let first = Budget::current().spend(70);
                let second = Budget::current().spend(70);
                (first, second, Budget::current().response_limit())
            })
            .await;
        assert_eq!(outcome, (Ok(()), Err(BudgetError::Total(100)), 10));
        // Outside a call, a read has a budget of its own.
        assert_eq!(Budget::current().spend(70), Ok(()));
    }
}
