fn is_result_block_iri(iri: &str) -> bool {
    let Some(suffix) = iri.strip_prefix("anthropic:ToolResultBlock_") else {
        return false;
    };
    let Some((timestamp, index)) = suffix.split_once('_') else {
        return false;
    };
    !timestamp.is_empty()
        && !index.is_empty()
        && timestamp.bytes().all(|b| b.is_ascii_digit())
        && index.bytes().all(|b| b.is_ascii_digit())
}

// The initial prompt measurement is supplied by the caller. Projection is lazy.
pub(super) fn on_overflow<T>(overflow: bool, project: impl FnOnce() -> Option<T>) -> Option<T> {
    if overflow {
        project()
    } else {
        None
    }
}

// Choose one persisted, readable result. The caller measures the resulting
// prompt again and reports the normal budget error if it still does not fit.
pub(super) fn largest_readable_result<'a>(
    candidates: impl IntoIterator<Item = (usize, &'a str, Option<&'a str>)>,
) -> Option<(usize, &'a str)> {
    candidates
        .into_iter()
        .filter_map(|(index, text, iri)| {
            let iri = iri.filter(|iri| is_result_block_iri(iri))?;
            // The replacement must be smaller than the original result.
            (text.len() > 512).then_some((index, text.len(), iri))
        })
        .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(&a.0)))
        .map(|(index, _, iri)| (index, iri))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evaluates_projection_only_after_structural_overflow() {
        use std::cell::Cell;
        for (overflow, reference, expected_measurements, expected_lookups) in
            [(false, true, 1, 0), (true, false, 1, 1), (true, true, 2, 1)]
        {
            let measurements = Cell::new(0);
            let lookups = Cell::new(0);
            // The initial exact prompt measurement is always performed once.
            measurements.set(measurements.get() + 1);
            let projected = on_overflow(overflow, || {
                lookups.set(lookups.get() + 1);
                reference.then_some(())
            });
            if projected.is_some() {
                measurements.set(measurements.get() + 1);
            }
            assert_eq!(measurements.get(), expected_measurements);
            assert_eq!(lookups.get(), expected_lookups);
        }
    }

    #[test]
    fn selects_only_large_persisted_readable_results() {
        let large = "x".repeat(190_000);
        assert_eq!(
            largest_readable_result([(0, "small", Some("anthropic:ToolResultBlock_1_0"))]),
            None
        );
        assert_eq!(largest_readable_result([(0, large.as_str(), None)]), None);
        assert_eq!(
            largest_readable_result([(0, large.as_str(), Some("synthetic:1"))]),
            None
        );
        assert_eq!(
            largest_readable_result([(0, large.as_str(), Some("anthropic:ToolResultBlock_1_0"))]),
            Some((0, "anthropic:ToolResultBlock_1_0"))
        );
    }

    #[test]
    fn selection_is_deterministic_and_never_changes_input() {
        let large = "x".repeat(1000);
        let before = large.clone();
        assert_eq!(
            largest_readable_result([
                (2, large.as_str(), Some("anthropic:ToolResultBlock_2_0")),
                (1, large.as_str(), Some("anthropic:ToolResultBlock_1_0")),
            ]),
            Some((1, "anthropic:ToolResultBlock_1_0"))
        );
        assert_eq!(large, before);
    }
}

// Historical results can be replaced only when their exact persisted reference
// and a matching call are available. Keep small results and current turns.
pub(super) fn historical_results<'a>(
    candidates: impl IntoIterator<Item = (usize, &'a str, Option<&'a str>, bool)>,
) -> Vec<(usize, &'a str)> {
    candidates.into_iter().filter_map(|(index, text, iri, eligible)| {
        let iri = iri.filter(|iri| eligible && is_result_block_iri(iri))?;
        (text.len() >= 4096).then_some((index, iri))
    }).collect()
}

#[cfg(test)]
mod historical_tests {
    use super::*;

    #[test]
    fn historical_projection_keeps_current_and_unreadable_results() {
        let large = "x".repeat(14_700);
        let selected = historical_results([
            (0, large.as_str(), Some("anthropic:ToolResultBlock_1_0"), true),
            (1, large.as_str(), Some("anthropic:ToolResultBlock_2_0"), true),
            (2, large.as_str(), None, true),
            (3, large.as_str(), Some("anthropic:ToolResultBlock_3_0"), false),
            (4, "small", Some("anthropic:ToolResultBlock_4_0"), true),
        ]);
        assert_eq!(selected, vec![(0, "anthropic:ToolResultBlock_1_0"), (1, "anthropic:ToolResultBlock_2_0")]);
    }
}
