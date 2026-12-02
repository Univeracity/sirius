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

const SUMMARY_OMISSION_RESERVE_TOKENS: usize = 40;
const DEFAULT_OMISSION_FETCH_HINT: &str = "narrow with --scope or raise --budget";

/// Packs ranked items up to `budget_tokens` and records a compact omission trace
/// (at most a single entry) so omissions never consume a large share of context.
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
    let mut used_tokens = 0usize;
    let mut omitted_count = 0usize;
    let mut omitted_tokens = 0usize;
    let mut first_omitted: Option<OmissionEntry> = None;
    let mut shared_fetch: Option<Option<String>> = None;

    for candidate in candidates {
        let cost = estimate_fn(&candidate);
        if used_tokens.saturating_add(cost) <= budget_tokens {
            used_tokens += cost;
            items.push(candidate);
        } else {
            let fetch = fetch_fn(&candidate);
            omitted_count += 1;
            omitted_tokens = omitted_tokens.saturating_add(cost);
            match &mut shared_fetch {
                None => shared_fetch = Some(Some(fetch.clone())),
                Some(Some(prev)) if prev != &fetch => shared_fetch = Some(None),
                _ => {}
            }
            if first_omitted.is_none() {
                first_omitted = Some(OmissionEntry {
                    item: name_fn(&candidate),
                    reason: "exceeds_context_budget".to_string(),
                    estimated_tokens: cost,
                    fetch_command: fetch,
                });
            }
        }
    }

    let omissions = match omitted_count {
        0 => Vec::new(),
        1 => first_omitted.into_iter().collect(),
        n => vec![OmissionEntry {
            item: format!("{n} omitted item(s)"),
            reason: "exceeds_context_budget".to_string(),
            estimated_tokens: omitted_tokens,
            fetch_command: shared_fetch
                .flatten()
                .unwrap_or_else(|| DEFAULT_OMISSION_FETCH_HINT.to_string()),
        }],
    };

    BudgetedPack {
        items,
        used_tokens,
        budget_tokens,
        omissions,
    }
}

/// Packs ranked items while accounting for both fixed response-envelope tokens and
/// the compact omission summary (when items are omitted), keeping the total serialized
/// response within `total_budget` whenever possible.
pub fn pack_within_total_budget<T, FEstimate, FName, FFetch>(
    candidates: Vec<T>,
    total_budget: usize,
    envelope_tokens: usize,
    estimate_fn: FEstimate,
    name_fn: FName,
    fetch_fn: FFetch,
) -> BudgetedPack<T>
where
    FEstimate: Fn(&T) -> usize,
    FName: Fn(&T) -> String,
    FFetch: Fn(&T) -> String,
{
    let available_if_all_fit = total_budget.saturating_sub(envelope_tokens);
    let all_items_tokens = candidates
        .iter()
        .map(&estimate_fn)
        .fold(0usize, usize::saturating_add);

    if all_items_tokens <= available_if_all_fit {
        return BudgetedPack {
            items: candidates,
            used_tokens: envelope_tokens.saturating_add(all_items_tokens),
            budget_tokens: total_budget,
            omissions: Vec::new(),
        };
    }

    let item_budget = available_if_all_fit.saturating_sub(SUMMARY_OMISSION_RESERVE_TOKENS);
    let mut packed = pack_with_budget(candidates, item_budget, estimate_fn, name_fn, fetch_fn);
    let omission_tokens = if packed.omissions.is_empty() {
        0
    } else {
        serde_json::to_string(&packed.omissions)
            .map(|s| estimate_tokens(&s))
            .unwrap_or(SUMMARY_OMISSION_RESERVE_TOKENS)
    };
    packed.used_tokens = envelope_tokens
        .saturating_add(packed.used_tokens)
        .saturating_add(omission_tokens);
    packed.budget_tokens = total_budget;
    packed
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

    #[test]
    fn pack_with_budget_collapses_multiple_omissions_to_single_summary() {
        let items: Vec<(String, usize)> = (0..50).map(|i| (format!("sym_{i}"), 10)).collect();
        let packed = pack_with_budget(
            items,
            30,
            |(_, cost)| *cost,
            |(name, _)| name.clone(),
            |(name, _)| format!("sirius explain {name}"),
        );

        assert_eq!(packed.items.len(), 3);
        assert_eq!(packed.omissions.len(), 1);
        assert_eq!(packed.omissions[0].item, "47 omitted item(s)");
        assert_eq!(packed.omissions[0].reason, "exceeds_context_budget");
        assert_eq!(packed.omissions[0].estimated_tokens, 470);
        assert_eq!(
            packed.omissions[0].fetch_command,
            DEFAULT_OMISSION_FETCH_HINT
        );
    }

    #[test]
    fn pack_with_budget_preserves_uniform_fetch_command_in_summary() {
        let items: Vec<(String, usize)> = (0..10).map(|i| (format!("diag_{i}"), 10)).collect();
        let packed = pack_with_budget(
            items,
            20,
            |(_, cost)| *cost,
            |(name, _)| name.clone(),
            |_| "read .sirius-artifacts/run.log".to_string(),
        );

        assert_eq!(packed.items.len(), 2);
        assert_eq!(packed.omissions.len(), 1);
        assert_eq!(packed.omissions[0].item, "8 omitted item(s)");
        assert_eq!(
            packed.omissions[0].fetch_command,
            "read .sirius-artifacts/run.log"
        );
    }

    #[test]
    fn pack_within_total_budget_accounts_for_envelope_and_omission_summary() {
        let items: Vec<(String, usize)> = (0..20).map(|i| (format!("sym_{i}"), 50)).collect();
        let packed = pack_within_total_budget(
            items,
            300,
            60,
            |(_, cost)| *cost,
            |(name, _)| name.clone(),
            |(name, _)| format!("sirius explain {name}"),
        );

        assert_eq!(packed.budget_tokens, 300);
        assert_eq!(packed.omissions.len(), 1);
        assert!(
            packed.used_tokens <= 300,
            "expected total used_tokens <= 300, got {}",
            packed.used_tokens
        );
        // 300 - 60 (envelope) - 40 (reserve) = 200 -> 4 items of 50 tokens.
        assert_eq!(packed.items.len(), 4);

        // When everything fits inside total_budget - envelope, no omission reserve is lost.
        let small: Vec<(String, usize)> = (0..4).map(|i| (format!("sym_{i}"), 50)).collect();
        let packed_all = pack_within_total_budget(
            small,
            260,
            60,
            |(_, cost)| *cost,
            |(name, _)| name.clone(),
            |(name, _)| format!("sirius explain {name}"),
        );
        assert_eq!(packed_all.items.len(), 4);
        assert!(packed_all.omissions.is_empty());
        assert_eq!(packed_all.used_tokens, 260);
    }
}
