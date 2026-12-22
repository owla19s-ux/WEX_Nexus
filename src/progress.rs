//! Summarize a complete population. A batch or window cannot stand in for it.
use serde::{Deserialize, Serialize};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Counts {
    pub total: u64,
    pub completed: u64,
    pub failed: u64,
    pub interrupted: u64,
}

#[derive(Serialize)]
pub struct Summary {
    #[serde(flatten)]
    counts: Counts,
    without_terminal_state: u64,
}

impl Counts {
    pub fn valid(&self) -> bool {
        u128::from(self.completed) + u128::from(self.failed) + u128::from(self.interrupted)
            <= u128::from(self.total)
    }
    pub fn summarize(self) -> Option<Summary> {
        let remaining = self
            .total
            .checked_sub(self.completed)?
            .checked_sub(self.failed)?
            .checked_sub(self.interrupted)?;
        Some(Summary {
            counts: self,
            without_terminal_state: remaining,
        })
    }
}

impl Summary {
    pub fn describe(&self) -> String {
        let c = &self.counts;
        format!(
            "共 {} 项，成功 {} 项，失败 {} 项，中断 {} 项，尚无终态 {} 项。",
            c.total, c.completed, c.failed, c.interrupted, self.without_terminal_state
        )
    }

    pub fn exceptions(&self) -> String {
        let c = &self.counts;
        if c.failed == 0 && c.interrupted == 0 {
            "当前没有失败或中断记录。".to_owned()
        } else {
            format!(
                "失败 {} 项，中断 {} 项，合计 {} 项。",
                c.failed,
                c.interrupted,
                c.failed + c.interrupted
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn independent_counts() {
        let input = Counts {
            total: 4,
            completed: 2,
            failed: 1,
            interrupted: 1,
        };
        assert_eq!(input.summarize().unwrap().without_terminal_state, 0);
        let bad = Counts {
            total: u64::MAX,
            completed: u64::MAX,
            failed: 1,
            interrupted: 0,
        };
        assert!(bad.summarize().is_none());
    }

    #[test]
    fn reject_partial_or_window_input() {
        assert!(
            serde_json::from_value::<Counts>(json!({"total":4,"completed":3,"failed":0})).is_err()
        );
        assert!(serde_json::from_value::<Counts>(
            json!({"total":4,"completed":3,"failed":0,"interrupted":0,"start":0})
        )
        .is_err());
    }
}
