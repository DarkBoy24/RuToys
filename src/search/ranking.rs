//! Deterministic fuzzy matching and result ranking.

use std::cmp::Ordering;

use crate::search::result::{ProviderId, SearchResult};

/// Priority bonus used only to break exact score ties (lower runs first).
fn provider_priority(provider: ProviderId) -> u8 {
    match provider {
        ProviderId::APPLICATIONS => 0,
        ProviderId::CALCULATOR => 1,
        ProviderId::SETTINGS => 2,
        ProviderId::COMMANDS => 3,
        _ => 4,
    }
}

/// Scores a pre-normalized query against a pre-normalized candidate string.
///
/// Returns `None` when the query is not a prefix, word-boundary prefix, substring,
/// acronym prefix, or ordered subsequence of the candidate. Higher is better.
pub fn fuzzy_score(query: &str, candidate: &str) -> Option<f32> {
    if query.is_empty() || candidate.is_empty() {
        return None;
    }
    if query == candidate {
        return Some(1.0);
    }

    let q_chars = query.chars().count() as f32;
    let c_chars = candidate.chars().count() as f32;
    if c_chars < q_chars {
        return None;
    }

    if candidate.starts_with(query) {
        let extra = (c_chars - q_chars).max(0.0);
        return Some((0.97 - extra * 0.004).clamp(0.80, 0.97));
    }

    // Word-boundary prefix match (e.g. query "code" vs "visual studio code").
    if let Some(score) = word_boundary_score(query, candidate, q_chars, c_chars) {
        return Some(score);
    }

    // Acronym match (e.g. "vsc" vs "visual studio code").
    if let Some(score) = acronym_score(query, candidate) {
        return Some(score);
    }

    // Substring match anywhere.
    if let Some(byte_idx) = candidate.find(query) {
        let char_pos = candidate[..byte_idx].chars().count() as f32;
        let extra = (c_chars - q_chars).max(0.0);
        let score = 0.84 - char_pos * 0.006 - extra * 0.001;
        return Some(score.clamp(0.60, 0.84));
    }

    // Ordered subsequence with gap/coverage penalties.
    let mut query_iter = query.chars().peekable();
    let mut first_match: Option<usize> = None;
    let mut gaps = 0usize;
    for (idx, ch) in candidate.chars().enumerate() {
        if let Some(&wanted) = query_iter.peek() {
            if ch == wanted {
                query_iter.next();
                if first_match.is_none() {
                    first_match = Some(idx);
                }
                continue;
            }
        }
        if first_match.is_some() {
            gaps += 1;
        }
    }
    if query_iter.peek().is_some() {
        return None;
    }
    let leading = first_match.unwrap_or(0) as f32;
    let penalty = ((leading + gaps as f32) / c_chars).clamp(0.0, 1.0);
    let coverage = (q_chars / c_chars).clamp(0.0, 1.0);
    Some((0.20 + 0.38 * coverage + 0.18 * (1.0 - penalty)).clamp(0.25, 0.58))
}

fn word_boundary_score(query: &str, candidate: &str, q_chars: f32, c_chars: f32) -> Option<f32> {
    let mut prev_is_sep = true;
    for (char_idx, (byte_idx, ch)) in candidate.char_indices().enumerate() {
        if prev_is_sep && candidate[byte_idx..].starts_with(query) {
            let extra = (c_chars - q_chars).max(0.0);
            let score = 0.92 - char_idx as f32 * 0.005 - extra * 0.001;
            return Some(score.clamp(0.76, 0.92));
        }
        prev_is_sep = is_separator(ch);
    }
    None
}

fn acronym_score(query: &str, candidate: &str) -> Option<f32> {
    let mut acronym = String::new();
    let mut prev_is_sep = true;
    for ch in candidate.chars() {
        if prev_is_sep && !is_separator(ch) {
            acronym.push(ch);
        }
        prev_is_sep = is_separator(ch);
    }
    if acronym.len() < 2 {
        return None;
    }
    if acronym.starts_with(query) {
        let extra = (acronym.chars().count() as f32 - query.chars().count() as f32).max(0.0);
        Some((0.80 - extra * 0.01).clamp(0.70, 0.80))
    } else {
        None
    }
}

fn is_separator(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, '-' | '_' | '.' | '/' | '\\' | '(' | ')' | '[' | ']')
}

/// Multi-token score: every token must match the candidate; the average is nudged
/// slightly when the full normalized phrase is contained verbatim.
pub fn best_score(query: &str, candidate: &str) -> Option<f32> {
    let tokens: Vec<&str> = query.split_whitespace().collect();
    if tokens.is_empty() || candidate.is_empty() {
        return None;
    }
    let mut sum = 0.0f32;
    for token in &tokens {
        let score = fuzzy_score(token, candidate)
            .or_else(|| token_scores_against_words(token, candidate))?;
        sum += score;
    }
    let mut score = sum / tokens.len() as f32;
    if tokens.len() > 1 && candidate.contains(query) {
        score = (score + 0.04).min(1.0);
    }
    Some(score)
}

/// Fallback for a token that spans multiple words only as a subsequence (already handled
/// by `fuzzy_score`); this function allows matching a token against individual candidate
/// words when the token itself is longer than a single word's prefix.
fn token_scores_against_words(token: &str, candidate: &str) -> Option<f32> {
    candidate
        .split(is_separator)
        .filter(|word| !word.is_empty())
        .filter_map(|word| fuzzy_score(token, word))
        .fold(None, |best: Option<f32>, score| {
            Some(best.map_or(score, |b| b.max(score)))
        })
}

fn cmp_ignore_case(a: &str, b: &str) -> Ordering {
    let mut ai = a.chars().flat_map(char::to_lowercase);
    let mut bi = b.chars().flat_map(char::to_lowercase);
    loop {
        match (ai.next(), bi.next()) {
            (Some(ac), Some(bc)) => match ac.cmp(&bc) {
                Ordering::Equal => continue,
                other => return other,
            },
            (Some(_), None) => return Ordering::Greater,
            (None, Some(_)) => return Ordering::Less,
            (None, None) => return Ordering::Equal,
        }
    }
}

/// Deterministically orders results by score (desc), provider priority, title, then id,
/// and truncates to `limit`.
pub fn rank_results(results: &mut Vec<SearchResult>, limit: usize) {
    results.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| provider_priority(a.provider).cmp(&provider_priority(b.provider)))
            .then_with(|| cmp_ignore_case(&a.title, &b.title))
            .then_with(|| a.id.cmp(&b.id))
    });
    results.truncate(limit);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::result::{Action, ResultKind};

    fn result(provider: ProviderId, key: &str, title: &str, score: f32) -> SearchResult {
        SearchResult::new(
            provider,
            key,
            title,
            "",
            ResultKind::Application,
            score,
            Action::None,
        )
    }

    #[test]
    fn fuzzy_matching_is_case_insensitive_when_normalized() {
        let query = crate::search::query::normalize("ChRoMe");
        let candidate = crate::search::query::normalize("Google Chrome");
        assert!(fuzzy_score(&query, &candidate).unwrap() > 0.8);
    }

    #[test]
    fn fuzzy_scores_prefix_word_contains_acronym_and_subsequence() {
        let exact = fuzzy_score("chrome", "chrome").unwrap();
        let prefix = fuzzy_score("chr", "chrome").unwrap();
        let word = fuzzy_score("code", "visual studio code").unwrap();
        let contains = fuzzy_score("rome", "chrome").unwrap();
        let acronym = fuzzy_score("vsc", "visual studio code").unwrap();
        let subseq = fuzzy_score("vsde", "visual studio code").unwrap();
        assert!(exact > prefix, "{exact} > {prefix}");
        assert!(prefix > contains, "{prefix} > {contains}");
        assert!(word > contains, "{word} > {contains}");
        assert!(word > acronym, "{word} > {acronym}");
        assert!((0.70..=0.82).contains(&acronym));
        assert!(subseq > 0.0 && subseq < contains);
        assert!(fuzzy_score("zzz", "visual studio code").is_none());
        assert!(fuzzy_score("", "anything").is_none());
    }

    #[test]
    fn multi_token_matching_requires_every_token() {
        assert!(best_score("visual code", "visual studio code").is_some());
        assert!(best_score("visual zzz", "visual studio code").is_none());
        assert!(best_score("vs code", "visual studio code").is_some());
    }

    #[test]
    fn ranking_is_deterministic_and_truncates() {
        let mut results = vec![
            result(ProviderId::SETTINGS, "b", "Beta", 0.8),
            result(ProviderId::APPLICATIONS, "a", "Alpha", 0.8),
            result(ProviderId::APPLICATIONS, "c", "Alpha", 0.8),
            result(ProviderId::CALCULATOR, "d", "Calc", 0.95),
            result(ProviderId::APPLICATIONS, "e", "Low", 0.2),
        ];
        rank_results(&mut results, 3);
        let titles: Vec<&str> = results.iter().map(|r| r.title.as_ref()).collect();
        assert_eq!(titles, vec!["Calc", "Alpha", "Alpha"]);
        assert_eq!(results[1].id.key.as_ref(), "a");
        assert_eq!(results[2].id.key.as_ref(), "c");
    }
}
