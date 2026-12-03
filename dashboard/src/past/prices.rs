//! What tokens cost where no program wrote the cost down: Claude Code's requests and
//! Antigravity's transcripts, one by one. OMP writes the cost of each request itself, and
//! Claude Code the total of a session.
//!
//! Only models with verified prices from OMP's catalog are in this table. A model that is not
//! gets its tokens counted and "no price known": nothing is guessed.

use super::Tokens;

/// When the prices below were checked, against OMP's catalog (`~/.omp/agent/models.db`),
/// which agrees with Anthropic's rule: a cache write kept five minutes costs 1.25 times the
/// input price, one kept an hour twice.
pub const CHECKED: &str = "2026-12-02";

/// US dollars per million tokens.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Price {
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
    pub write_5m: f64,
    pub write_1h: f64,
}

const fn per_million(input: f64, output: f64, cache_read: f64, write_5m: f64, write_1h: f64) -> Price {
    Price {
        input,
        output,
        cache_read,
        write_5m,
        write_1h,
    }
}

const TABLE: [(&str, Price); 9] = [
    ("claude-opus-5-5", per_million(4.0, 20.0, 0.2, 5.0, 8.0)),
    ("claude-sonnet-5-5", per_million(2.0, 10.0, 0.1, 2.5, 4.0)),
    ("claude-sonnet-5", per_million(3.0, 15.0, 0.3, 3.75, 6.0)),
    ("claude-haiku-4-5", per_million(1.0, 5.0, 0.1, 1.25, 2.0)),
    // Google Gemini models verified against ~/.omp/agent/models.db (2026-12-02).
    ("gemini-4-neon", per_million(3.0, 15.0, 0.15, 0.0, 0.0)),
    ("gemini-4-carbon", per_million(4.0, 20.0, 0.2, 0.0, 0.0)),
    ("gemini-4-argon", per_million(4.0, 20.0, 0.2, 0.0, 0.0)),
    ("gemini-4-hydrogen", per_million(1.5, 7.5, 0.075, 0.0, 0.0)),
    ("gemini-3.8-flash", per_million(0.75, 3.75, 0.075, 0.0, 0.0)),
];

/// Strips trailing date (`-20251001`) and Antigravity effort/tier suffixes (`-xhigh`, `-high`,
/// `-medium`, `-low`, `-max`, `-tiered`) to match the base model price.
fn base_model(mut model: &str) -> &str {
    loop {
        if let Some((name, date)) = model.rsplit_once('-')
            && date.len() == 8
            && date.bytes().all(|byte| byte.is_ascii_digit())
        {
            model = name;
            continue;
        }
        if let Some((name, suffix)) = model.rsplit_once('-')
            && matches!(suffix, "xhigh" | "high" | "medium" | "low" | "max" | "tiered")
        {
            model = name;
            continue;
        }
        return model;
    }
}

/// The price of `model`, also when named with a date (`claude-haiku-4-5-20251001`) or an
/// Antigravity reasoning-effort suffix (`gemini-4-neon-xhigh`, `claude-opus-5-5-medium`).
pub fn price(model: &str) -> Option<Price> {
    let base = base_model(model);
    TABLE
        .iter()
        .find(|(name, _)| *name == model || *name == base)
        .map(|(_, price)| *price)
}

/// What `tokens` of `model` cost, in US dollars. Thinking is part of the output.
pub(super) fn cost(model: &str, tokens: &Tokens) -> Option<f64> {
    let price = price(model)?;
    let write_5m = tokens.cache_write.saturating_sub(tokens.write_1h).max(0);
    let dollars = tokens.input as f64 * price.input
        + tokens.output as f64 * price.output
        + tokens.cache_read as f64 * price.cache_read
        + write_5m as f64 * price.write_5m
        + tokens.write_1h as f64 * price.write_1h;
    Some(dollars / 1_000_000.0)
}

/// Whether models of `provider` run on this PC, which costs no money.
pub(super) fn is_local(provider: &str) -> bool {
    matches!(
        provider.to_ascii_lowercase().as_str(),
        "ollama"
            | "llama.cpp"
            | "llama-cpp"
            | "llamacpp"
            | "lmstudio"
            | "lm-studio"
            | "local"
            | "vllm"
            | "llama-swap"
            | "llama_swap"
            | "llama-server"
            | "llama_server"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_writes_cost_more_the_longer_they_are_kept() {
        let tokens = Tokens {
            input: 1_000_000,
            output: 1_000_000,
            cache_read: 1_000_000,
            cache_write: 3_000_000,
            write_1h: 1_000_000,
            ..Tokens::default()
        };
        // 4 in + 20 out + 0.2 read + 2 × 5 (five minutes) + 1 × 8 (an hour).
        let dollars = cost("claude-opus-5-5", &tokens).unwrap();
        assert!((dollars - 42.2).abs() < 1e-9, "{dollars}");
    }

    #[test]
    fn a_dated_name_has_its_model_s_price_and_an_unknown_one_none() {
        assert_eq!(price("claude-haiku-4-5-20251001"), price("claude-haiku-4-5"));
        assert!(price("claude-haiku-4-5").is_some());
        assert_eq!(price("gpt-9"), None);
        assert_eq!(cost("claude-mythos-5-2", &Tokens::default()), None);
    }

    #[test]
    fn models_on_this_pc_cost_nothing() {
        for local in [
            "ollama",
            "vllm",
            "vLLM",
            "llama-swap",
            "llama_swap",
            "llama-server",
            "llama_server",
        ] {
            assert!(is_local(local), "{local} should be local");
        }
        assert!(!is_local("anthropic"));
    }

    #[test]
    fn write_5m_clamps_to_zero_when_write_1h_exceeds_cache_write() {
        let tokens = Tokens {
            cache_write: 500_000,
            write_1h: 1_000_000,
            ..Tokens::default()
        };
        // Only 1M * 8.0 / 1M = $8.0, never subtracted for negative write_5m.
        let dollars = cost("claude-opus-5-5", &tokens).unwrap();
        assert!((dollars - 8.0).abs() < 1e-9, "{dollars}");
    }

    #[test]
    fn antigravity_gemini_and_effort_suffix_models_price_accurately() {
        assert_eq!(price("gemini-4-neon-xhigh"), price("gemini-4-neon"));
        assert_eq!(price("gemini-4-carbon-high"), price("gemini-4-carbon"));
        assert_eq!(price("gemini-4-hydrogen-tiered-high"), price("gemini-4-hydrogen"));
        assert_eq!(price("gemini-3.8-flash-low"), price("gemini-3.8-flash"));
        assert_eq!(price("claude-opus-5-5-medium"), price("claude-opus-5-5"));

        let tokens = Tokens {
            input: 1_000_000,
            output: 1_000_000,
            cache_read: 1_000_000,
            ..Tokens::default()
        };
        // Gemini 4 Neon: $3 in + $15 out + $0.15 cache read = $18.15.
        let dollars = cost("gemini-4-neon-xhigh", &tokens).unwrap();
        assert!((dollars - 18.15).abs() < 1e-9, "{dollars}");
    }
}
