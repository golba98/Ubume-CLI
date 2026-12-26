//! Token counts the app observed from its own Local runs: the exact numbers the agent
//! harness reports. Totals cover the current conversation and are cleared by `/clear`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use crate::clock::Millis;
use crate::providers::types::ProviderContextUsage;

/// The token counts of the most recent Local request.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LocalUsageLast {
    /// Tokens sent with the request.
    pub input_tokens: f64,
    /// Tokens the model produced.
    pub output_tokens: f64,
    /// Tokens held in the context window afterwards.
    pub context_tokens: f64,
    /// When the counts were reported.
    pub at: Millis,
}

/// What one usage scope has used in the current conversation.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LocalUsageRecord {
    /// The most recent request.
    pub last: Option<LocalUsageLast>,
    /// Input tokens over the conversation.
    pub total_input_tokens: f64,
    /// Output tokens over the conversation.
    pub total_output_tokens: f64,
    /// Requests counted.
    pub request_count: f64,
}

/// The conversation's Local token counts per usage scope. Clones share one tracker, so the
/// run loop that records counts and the usage panel that reads them can each hold it.
#[derive(Debug, Clone, Default)]
pub struct LocalUsageTracker {
    records: Arc<Mutex<HashMap<String, LocalUsageRecord>>>,
}

impl LocalUsageTracker {
    /// An empty tracker.
    pub fn new() -> LocalUsageTracker {
        LocalUsageTracker::default()
    }

    fn records(&self) -> MutexGuard<'_, HashMap<String, LocalUsageRecord>> {
        self.records
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Adds one request's exact counts. A re-report after compaction and estimated counts
    /// are ignored, so nothing is counted twice.
    pub fn record_context_usage(&self, scope_key: &str, usage: &ProviderContextUsage, at: Millis) {
        if usage.compacted == Some(true) || !usage.exact {
            return;
        }
        let (input, output) = (usage.input_tokens as f64, usage.output_tokens as f64);
        let mut records = self.records();
        let record = records.entry(scope_key.to_string()).or_default();
        record.last = Some(LocalUsageLast {
            input_tokens: input,
            output_tokens: output,
            context_tokens: usage.context_tokens as f64,
            at,
        });
        record.total_input_tokens += input.max(0.0);
        record.total_output_tokens += output.max(0.0);
        record.request_count += 1.0;
    }

    /// The conversation's counts for a scope, if any request was recorded.
    pub fn get(&self, scope_key: &str) -> Option<LocalUsageRecord> {
        self.records().get(scope_key).cloned()
    }

    /// Forgets every count, when a new conversation starts.
    pub fn reset(&self) {
        self.records().clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usage(input: u64, output: u64, context: u64) -> ProviderContextUsage {
        ProviderContextUsage {
            input_tokens: input,
            output_tokens: output,
            context_tokens: context,
            context_window: None,
            exact: true,
            compacted: None,
        }
    }

    #[test]
    fn exact_counts_accumulate_and_compaction_or_estimates_do_not() {
        let tracker = LocalUsageTracker::new();
        tracker.record_context_usage("scope", &usage(10, 2, 12), 1.0);
        tracker.record_context_usage("scope", &usage(20, 3, 35), 2.0);
        let mut compacted = usage(20, 3, 35);
        compacted.compacted = Some(true);
        tracker.record_context_usage("scope", &compacted, 3.0);
        let mut estimate = usage(99, 99, 99);
        estimate.exact = false;
        tracker.record_context_usage("scope", &estimate, 4.0);
        let record = tracker.clone().get("scope").unwrap();
        assert_eq!(record.request_count, 2.0);
        assert_eq!(record.total_input_tokens, 30.0);
        assert_eq!(record.total_output_tokens, 5.0);
        assert_eq!(record.last.unwrap().at, 2.0);
        assert_eq!(tracker.get("other"), None);
        tracker.reset();
        assert_eq!(tracker.get("scope"), None);
    }
}
