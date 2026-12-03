//! Context-window pressure, for `baton watch`.
//!
//! An important limitation, stated here because the whole subcommand rests on
//! it: *context* consumption is readable from the session logs, but *plan or
//! quota* consumption is not. None of the three harnesses writes its
//! rate-limit standing to disk in a documented, stable place -- codex keeps
//! `rate_limit_status` in memory, and the other two only render it in their
//! own UI. So `watch` reports context pressure honestly and reports quota as
//! unknown rather than inventing a number.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContextUsage {
    pub used_tokens: u64,
    /// The model's context window, when the harness records it.
    pub window: Option<u64>,
}

impl ContextUsage {
    pub fn fraction(&self) -> Option<f64> {
        let w = self.window?;
        if w == 0 {
            return None;
        }
        Some(self.used_tokens as f64 / w as f64)
    }

    pub fn percent(&self) -> Option<f64> {
        self.fraction().map(|f| f * 100.0)
    }

    /// Whether context has crossed the warn threshold, e.g. 0.90.
    pub fn over(&self, threshold: f64) -> bool {
        self.fraction().is_some_and(|f| f >= threshold)
    }

    pub fn describe(&self) -> String {
        match (self.window, self.percent()) {
            (Some(w), Some(p)) => format!(
                "{}k/{}k context ({:.0}%)",
                self.used_tokens / 1000,
                w / 1000,
                p
            ),
            _ => format!("{}k context used (window unknown)", self.used_tokens / 1000),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percent_needs_a_known_window() {
        let u = ContextUsage {
            used_tokens: 50_000,
            window: None,
        };
        assert!(u.percent().is_none());
        assert!(!u.over(0.5));
        assert!(u.describe().contains("window unknown"));
    }

    #[test]
    fn threshold_and_description() {
        let u = ContextUsage {
            used_tokens: 190_000,
            window: Some(200_000),
        };
        assert!(u.over(0.9));
        assert!(!u.over(0.99));
        assert_eq!(u.describe(), "190k/200k context (95%)");
    }

    #[test]
    fn zero_window_does_not_divide_by_zero() {
        let u = ContextUsage {
            used_tokens: 1,
            window: Some(0),
        };
        assert!(u.fraction().is_none());
    }
}
