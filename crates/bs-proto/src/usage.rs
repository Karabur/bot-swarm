//! Normalized LLM token usage shared by harnesses, storage, and the World Graph.

use serde::{Deserialize, Serialize};
use std::ops::AddAssign;

/// Token counts reported by an LLM provider or CLI harness.
///
/// Providers count tokens in different ways. Adapters normalize to these rules:
/// - `input_tokens` counts prompt tokens billed at the normal input rate. It does not include
///   `cache_read_tokens` or `cache_write_tokens`.
/// - `output_tokens` counts all generated tokens, including reasoning tokens.
/// - `reasoning_tokens` is the part of `output_tokens` spent on reasoning (when reported).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TokenUsage {
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub cache_read_tokens: u64,
    #[serde(default)]
    pub cache_write_tokens: u64,
    #[serde(default)]
    pub reasoning_tokens: u64,
}

impl TokenUsage {
    /// Returns `true` when every counter is zero.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// All prompt tokens (normal input plus cache reads and cache writes).
    pub fn total_input_tokens(&self) -> u64 {
        self.input_tokens
            .saturating_add(self.cache_read_tokens)
            .saturating_add(self.cache_write_tokens)
    }

    /// All prompt and generated tokens.
    pub fn total_tokens(&self) -> u64 {
        self.total_input_tokens().saturating_add(self.output_tokens)
    }
}

impl AddAssign for TokenUsage {
    fn add_assign(&mut self, rhs: Self) {
        self.input_tokens = self.input_tokens.saturating_add(rhs.input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(rhs.output_tokens);
        self.cache_read_tokens = self.cache_read_tokens.saturating_add(rhs.cache_read_tokens);
        self.cache_write_tokens = self
            .cache_write_tokens
            .saturating_add(rhs.cache_write_tokens);
        self.reasoning_tokens = self.reasoning_tokens.saturating_add(rhs.reasoning_tokens);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_and_totals() {
        let mut a = TokenUsage {
            input_tokens: 10,
            output_tokens: 5,
            cache_read_tokens: 3,
            cache_write_tokens: 2,
            reasoning_tokens: 1,
        };
        a += a;
        assert_eq!(a.input_tokens, 20);
        assert_eq!(a.total_input_tokens(), 30);
        assert_eq!(a.total_tokens(), 40);
        assert!(!a.is_empty());
        assert!(TokenUsage::default().is_empty());
        let decoded: TokenUsage = serde_json::from_str("{\"input_tokens\":7}").unwrap_or_default();
        assert_eq!(decoded.input_tokens, 7);
    }
}
