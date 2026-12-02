use crate::protocol::{BudgetedPack, OmissionEntry};

/// Fast deterministic token estimate (~4 characters per token).
pub fn estimate_tokens(text: &str) -> usize {
    let chars = text.chars().count();
    if chars == 0 {
        0
    } else {
        chars.div_ceil(4)
    }
}

const MAX_DETAILED_OMISSIONS: usize = 12;

/// Packs ranked items up to `budget_tokens` and records a bounded, explainable omission trace
/// for anything excluded (capped to avoid omission traces themselves blowing up context).
pub fn pack_with_budget<T, FEstimate, FName, FFetch>(
    candidates: Vec<T>,
    budget_tokens: usize,
    estimate_fn: FEstimate,
    name_fn: FName,
    fetch_fn: FFetch,
) -> BudgetedPack<T>
where
    FEstimate: Fn(&T) -> usize,
    FName: Fn(&T) -> String,
    FFetch: Fn(&T) -> String,
{
    let mut items = Vec::new();
    let mut omissions = Vec::new();
    let mut used_tokens = 0usize;
    let mut extra_omitted_count = 0usize;
    let mut extra_omitted_tokens = 0usize;

    for candidate in candidates {
        let cost = estimate_fn(&candidate);
        if used_tokens.saturating_add(cost) <= budget_tokens {
            used_tokens += cost;
            items.push(candidate);
        } else if omissions.len() < MAX_DETAILED_OMISSIONS {
            omissions.push(OmissionEntry {
                item: name_fn(&candidate),
                reason: "exceeds_context_budget".to_string(),
                estimated_tokens: cost,
                fetch_command: fetch_fn(&candidate),
            });
        } else {
            extra_omitted_count += 1;
            extra_omitted_tokens = extra_omitted_tokens.saturating_add(cost);
        }
    }

    if extra_omitted_count > 0 {
        omissions.push(OmissionEntry {
            item: format!("... and {extra_omitted_count} additional omitted item(s)"),
            reason: "omission_trace_capped".to_string(),
            estimated_tokens: extra_omitted_tokens,
            fetch_command: "narrow with a path scope or raise --budget".to_string(),
        });
    }

    BudgetedPack {
        items,
        used_tokens,
        budget_tokens,
        omissions,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn estimate_tokens_handles_empty_and_rounding() {
        assert_eq!(estimate_tokens(""), 0);
        assert_eq!(estimate_tokens("a"), 1);
        assert_eq!(estimate_tokens("abcd"), 1);
        assert_eq!(estimate_tokens("abcde"), 2);
    }

    #[test]
    fn pack_with_budget_emits_omission_trace() {
        let items = vec![("fn alpha()", 4), ("fn beta()", 5), ("fn gamma()", 4)];
        let packed = pack_with_budget(
            items,
            8,
            |(_, cost)| *cost,
            |(name, _)| (*name).to_string(),
            |(name, _)| format!("sirius explain {name}"),
        );

        assert_eq!(packed.items.len(), 2);
        assert_eq!(packed.used_tokens, 8);
        assert_eq!(packed.omissions.len(), 1);
        assert_eq!(packed.omissions[0].item, "fn beta()");
        assert_eq!(packed.omissions[0].reason, "exceeds_context_budget");
        assert_eq!(
            packed.omissions[0].fetch_command,
            "sirius explain fn beta()"
        );
    }
}
