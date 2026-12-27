//! Selection is based on complete turns. The caller measures the rendered template.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Window {
    pub start: usize,
    pub summary: bool,
}

pub(super) fn select_window(
    groups: usize,
    has_summary: bool,
    mut fits: impl FnMut(Window) -> bool,
) -> Window {
    let last = groups.saturating_sub(1);
    // The summary is part of the minimum context when one exists.
    let summary = has_summary;
    let full = Window { start: 0, summary };
    if last == 0 || fits(full) {
        return full;
    }
    let mut low = 1;
    let mut high = last;
    if !fits(Window {
        start: last,
        summary,
    }) {
        // The caller must report the exact error for an indivisible current turn.
        return Window {
            start: last,
            summary,
        };
    }
    while low < high {
        let mid = low + (high - low) / 2;
        if fits(Window {
            start: mid,
            summary,
        }) {
            high = mid;
        } else {
            low = mid + 1;
        }
    }
    Window {
        start: low,
        summary,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn complete_history_that_fits_is_measured_only_once() {
        let mut measurements = 0;
        let window = select_window(20, true, |_| {
            measurements += 1;
            true
        });
        assert_eq!(
            window,
            Window {
                start: 0,
                summary: true
            }
        );
        assert_eq!(measurements, 1);
    }

    #[test]
    fn large_history_keeps_current_and_summary_with_output_reserved() {
        let sizes = [70_000, 80_000, 32_652, 2_000];
        let window = select_window(sizes.len(), true, |w| {
            1000 + if w.summary { 500 } else { 0 } + sizes[w.start..].iter().sum::<usize>() + 2048
                <= 65_536
        });
        assert_eq!(
            window,
            Window {
                start: 2,
                summary: true
            }
        );
    }

    #[test]
    fn summary_and_current_are_never_removed() {
        let window = select_window(3, true, |w| w.start >= 2 && !w.summary);
        assert_eq!(
            window,
            Window {
                start: 2,
                summary: true
            }
        );
    }

    #[test]
    fn indivisible_current_is_returned_for_explicit_error() {
        assert_eq!(
            select_window(2, false, |_| false),
            Window {
                start: 1,
                summary: false
            }
        );
    }
}
