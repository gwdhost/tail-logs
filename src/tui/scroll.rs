use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WrappedScrollState {
    pub selected_index: i64,
    pub scroll_top: i64,
    pub scroll_row_offset: i64,
}

impl WrappedScrollState {
    fn top_pos(&self) -> VisualPos {
        VisualPos {
            entry_idx: self.scroll_top,
            row_offset: self.scroll_row_offset,
        }
    }

    fn with_top(selected_index: i64, top: VisualPos) -> Self {
        Self {
            selected_index,
            scroll_top: top.entry_idx,
            scroll_row_offset: top.row_offset,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct VisualPos {
    pub entry_idx: i64,
    pub row_offset: i64,
}

impl VisualPos {
    pub fn new(entry_idx: i64, row_offset: i64) -> Self {
        Self {
            entry_idx,
            row_offset,
        }
    }
}

pub type RowCountFn<'a> = &'a dyn Fn(i64) -> i64;

fn safe_row_count(get_row_count: RowCountFn, entry_idx: i64) -> i64 {
    get_row_count(entry_idx).max(1)
}

pub fn compare_pos(a: VisualPos, b: VisualPos) -> Ordering {
    a.cmp(&b)
}

pub fn step_pos_forward(
    pos: VisualPos,
    steps: i64,
    total_entries: i64,
    get_row_count: RowCountFn,
) -> VisualPos {
    if total_entries <= 0 {
        return VisualPos::new(0, 0);
    }
    let mut e = pos.entry_idx.clamp(0, total_entries - 1);
    let mut r = pos
        .row_offset
        .min(safe_row_count(get_row_count, e) - 1)
        .max(0);
    let mut rem = steps.max(0);

    while rem > 0 {
        let count = safe_row_count(get_row_count, e);
        let avail_in_entry = count - 1 - r;
        if avail_in_entry >= rem {
            r += rem;
            rem = 0;
        } else {
            rem -= avail_in_entry;
            if e >= total_entries - 1 {
                r = count - 1;
                break;
            }
            e += 1;
            r = 0;
            rem -= 1;
        }
    }
    VisualPos::new(e, r)
}

pub fn step_pos_backward(pos: VisualPos, steps: i64, get_row_count: RowCountFn) -> VisualPos {
    let mut e = pos.entry_idx.max(0);
    let mut r = pos
        .row_offset
        .min(safe_row_count(get_row_count, e) - 1)
        .max(0);
    let mut rem = steps.max(0);

    while rem > 0 {
        if r >= rem {
            r -= rem;
            rem = 0;
        } else {
            rem -= r;
            if e == 0 {
                r = 0;
                break;
            }
            e -= 1;
            r = safe_row_count(get_row_count, e) - 1;
            rem -= 1;
        }
    }
    VisualPos::new(e, r)
}

/// Compute the top visual position that pins the very last visual row of the last entry
/// to the bottom of a viewport of height `body_h`.
pub fn compute_wrapped_bottom_top_pos(
    total_entries: i64,
    body_h: i64,
    get_row_count: RowCountFn,
) -> VisualPos {
    if total_entries <= 0 {
        return VisualPos::new(0, 0);
    }
    let last_idx = total_entries - 1;
    let last_row = safe_row_count(get_row_count, last_idx) - 1;
    step_pos_backward(
        VisualPos::new(last_idx, last_row),
        (body_h - 1).max(0),
        get_row_count,
    )
}

/// Clamp wrapped scroll state to valid bounds and prevent trailing blank rows
/// when content exists above the current scroll top.
pub fn clamp_wrapped_scroll_state(
    state: WrappedScrollState,
    total_entries: i64,
    body_h: i64,
    get_row_count: RowCountFn,
) -> WrappedScrollState {
    if total_entries <= 0 {
        return WrappedScrollState::default();
    }
    let h = body_h.max(1);
    let selected_index = state.selected_index.clamp(0, total_entries - 1);
    let mut scroll_top = state.scroll_top.clamp(0, total_entries - 1);
    let mut scroll_row_offset = state
        .scroll_row_offset
        .min(safe_row_count(get_row_count, scroll_top) - 1)
        .max(0);

    let max_top = compute_wrapped_bottom_top_pos(total_entries, h, get_row_count);
    if VisualPos::new(scroll_top, scroll_row_offset) > max_top {
        scroll_top = max_top.entry_idx;
        scroll_row_offset = max_top.row_offset;
    }

    WrappedScrollState {
        selected_index,
        scroll_top,
        scroll_row_offset,
    }
}

/// Returns true if the last entry is selected and its final wrapped row is visible.
pub fn is_at_wrapped_bottom(
    state: WrappedScrollState,
    total_entries: i64,
    body_h: i64,
    get_row_count: RowCountFn,
) -> bool {
    if total_entries <= 0 {
        return true;
    }
    let h = body_h.max(1);
    let last_idx = total_entries - 1;
    if state.selected_index < last_idx {
        return false;
    }
    let bottom_pos = step_pos_forward(state.top_pos(), h - 1, total_entries, get_row_count);
    let last_row_pos = VisualPos::new(last_idx, safe_row_count(get_row_count, last_idx) - 1);
    last_row_pos <= bottom_pos
}

/// Perform a single wrapped vertical scroll step (+1 down, -1 up).
///
/// - If the currently selected entry extends beyond the viewport in the scroll direction,
///   scroll 1 wrapped visual row without changing `selected_index`.
/// - Once at the end (scrolling down) or start (scrolling up) of the selected entry,
///   move `selected_index` to the next/previous entry:
///   - If the newly selected entry fits within `body_h`, ensure ALL of its wrapped rows are visible.
///   - If the newly selected entry is taller than `body_h`, align its start to the top (going down)
///     or its end to the bottom (going up) so subsequent steps scroll through it 1 wrapped row at a time.
pub fn step_wrapped_scroll(
    raw_state: WrappedScrollState,
    dir: i64,
    total_entries: i64,
    body_h: i64,
    get_row_count: RowCountFn,
) -> WrappedScrollState {
    if total_entries <= 0 {
        return WrappedScrollState::default();
    }
    let h = body_h.max(1);
    let state = clamp_wrapped_scroll_state(raw_state, total_entries, h, get_row_count);
    let clamp =
        |s: WrappedScrollState| clamp_wrapped_scroll_state(s, total_entries, h, get_row_count);

    let top_pos = state.top_pos();
    let bottom_pos = step_pos_forward(top_pos, h - 1, total_entries, get_row_count);

    let cur_count = safe_row_count(get_row_count, state.selected_index);
    let sel_start = VisualPos::new(state.selected_index, 0);
    let sel_end = VisualPos::new(state.selected_index, cur_count - 1);

    if dir > 0 {
        // If the selected entry is visible (or starts above) and its bottom extends below the viewport,
        // scroll down 1 wrapped line without advancing to the next entry yet.
        if sel_end > bottom_pos && sel_start <= bottom_pos {
            let next_top = step_pos_forward(top_pos, 1, total_entries, get_row_count);
            return clamp(WrappedScrollState::with_top(state.selected_index, next_top));
        }

        // Already at the end of the selected entry: move to the next entry if one exists.
        if state.selected_index >= total_entries - 1 {
            return state;
        }

        let next_sel = state.selected_index + 1;
        let next_count = safe_row_count(get_row_count, next_sel);
        let next_start = VisualPos::new(next_sel, 0);
        let next_end = VisualPos::new(next_sel, next_count - 1);

        let next_top = if next_count > h {
            // Entry cannot fit in the viewport: show from its first wrapped line.
            next_start
        } else if next_end > bottom_pos {
            // Align the last wrapped line of the newly selected entry to the bottom of the viewport.
            step_pos_backward(next_end, h - 1, get_row_count)
        } else if next_start < top_pos {
            next_start
        } else {
            top_pos
        };
        return clamp(WrappedScrollState::with_top(next_sel, next_top));
    }

    // Scrolling UP: if the selected entry is visible (or ends below) and its top extends above the
    // viewport, scroll up 1 wrapped line without moving to the previous entry yet.
    if sel_start < top_pos && sel_end >= top_pos {
        let next_top = step_pos_backward(top_pos, 1, get_row_count);
        return clamp(WrappedScrollState::with_top(state.selected_index, next_top));
    }

    // Already at the start of the selected entry: move to the previous entry if one exists.
    if state.selected_index <= 0 {
        return state;
    }

    let next_sel = state.selected_index - 1;
    let next_count = safe_row_count(get_row_count, next_sel);
    let next_start = VisualPos::new(next_sel, 0);
    let next_end = VisualPos::new(next_sel, next_count - 1);

    let next_top = if next_count > h {
        // Entry cannot fit in the viewport: show ending at its last wrapped line.
        step_pos_backward(next_end, h - 1, get_row_count)
    } else if next_start < top_pos {
        // Align the first wrapped line of the newly selected entry to the top of the viewport.
        next_start
    } else if next_end > bottom_pos {
        step_pos_backward(next_end, h - 1, get_row_count)
    } else {
        top_pos
    };
    clamp(WrappedScrollState::with_top(next_sel, next_top))
}

/// Scroll `delta` steps in wrapped mode (positive = down, negative = up),
/// memoizing entry row counts across the step loop.
pub fn scroll_wrapped(
    state: WrappedScrollState,
    delta: i64,
    total_entries: i64,
    body_h: i64,
    get_row_count: RowCountFn,
) -> WrappedScrollState {
    if total_entries <= 0 {
        return WrappedScrollState::default();
    }
    let cache: RefCell<HashMap<i64, i64>> = RefCell::new(HashMap::new());
    let cached_row_count = |idx: i64| -> i64 {
        if let Some(v) = cache.borrow().get(&idx) {
            return *v;
        }
        let v = safe_row_count(get_row_count, idx);
        cache.borrow_mut().insert(idx, v);
        v
    };

    if delta == 0 {
        return clamp_wrapped_scroll_state(state, total_entries, body_h, &cached_row_count);
    }

    let dir = if delta > 0 { 1 } else { -1 };
    let mut cur = clamp_wrapped_scroll_state(state, total_entries, body_h, &cached_row_count);
    for _ in 0..delta.abs() {
        let next = step_wrapped_scroll(cur, dir, total_entries, body_h, &cached_row_count);
        if next == cur {
            break;
        }
        cur = next;
    }
    cur
}

/// Ensure `selected_index` is visible during render when not auto-following.
/// Only adjusts the viewport if `selected_index` is completely off-screen (e.g. after a filter
/// change or terminal resize) so partially visible clicked rows or mid-scrolled tall entries
/// do not jump unexpectedly.
pub fn ensure_selected_visible_in_wrapped_window(
    raw_state: WrappedScrollState,
    total_entries: i64,
    body_h: i64,
    get_row_count: RowCountFn,
) -> WrappedScrollState {
    if total_entries <= 0 {
        return WrappedScrollState::default();
    }
    let h = body_h.max(1);
    let state = clamp_wrapped_scroll_state(raw_state, total_entries, h, get_row_count);
    let top_pos = state.top_pos();
    let bottom_pos = step_pos_forward(top_pos, h - 1, total_entries, get_row_count);
    let sel_count = safe_row_count(get_row_count, state.selected_index);
    let sel_start = VisualPos::new(state.selected_index, 0);
    let sel_end = VisualPos::new(state.selected_index, sel_count - 1);

    if sel_end < top_pos {
        // Completely above the viewport
        return clamp_wrapped_scroll_state(
            WrappedScrollState::with_top(state.selected_index, sel_start),
            total_entries,
            h,
            get_row_count,
        );
    }

    if sel_start > bottom_pos {
        // Completely below the viewport
        let next_top = if sel_count > h {
            sel_start
        } else {
            step_pos_backward(sel_end, h - 1, get_row_count)
        };
        return clamp_wrapped_scroll_state(
            WrappedScrollState::with_top(state.selected_index, next_top),
            total_entries,
            h,
            get_row_count,
        );
    }

    state
}

/// Determine whether a view should auto-follow new log entries after a scroll action.
/// Any upward scroll or any scroll position that is not at the bottom disables auto-follow
/// so incoming logs do not move the viewport. Scrolling down to the bottom re-enables
/// auto-follow unless the view is paused.
pub fn next_auto_follow_after_scroll(delta: i64, is_at_bottom: bool, paused: bool) -> bool {
    if delta < 0 || !is_at_bottom {
        return false;
    }
    !paused
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnwrappedScroll {
    pub selected_index: i64,
    pub scroll_top: i64,
    pub is_at_bottom: bool,
}

/// Compute the next scroll state for an unwrapped (1 visual row per entry) viewport.
pub fn scroll_unwrapped(
    selected_index: i64,
    scroll_top: i64,
    delta: i64,
    total_entries: i64,
    body_h: i64,
) -> UnwrappedScroll {
    if total_entries <= 0 {
        return UnwrappedScroll {
            selected_index: 0,
            scroll_top: 0,
            is_at_bottom: true,
        };
    }
    let h = body_h.max(1);
    let max_idx = total_entries - 1;
    let selected_index = (selected_index + delta).clamp(0, max_idx);
    let mut scroll_top = scroll_top;

    // Keep selected_index visible inside [scroll_top, scroll_top + h - 1]
    if selected_index < scroll_top {
        scroll_top = selected_index;
    } else if selected_index >= scroll_top + h {
        scroll_top = selected_index - h + 1;
    }

    let max_scroll = (total_entries - h).max(0);
    scroll_top = scroll_top.clamp(0, max_scroll);

    UnwrappedScroll {
        selected_index,
        scroll_top,
        is_at_bottom: scroll_top >= max_scroll && selected_index >= max_idx,
    }
}

/// Center a target entry in a wrapped viewport (or align its top to the viewport top
/// if it is taller than `body_h`).
pub fn center_wrapped_entry(
    entry_idx: i64,
    total_entries: i64,
    body_h: i64,
    get_row_count: RowCountFn,
) -> WrappedScrollState {
    if total_entries <= 0 {
        return WrappedScrollState::default();
    }
    let h = body_h.max(1);
    let target = entry_idx.clamp(0, total_entries - 1);
    let count = safe_row_count(get_row_count, target);
    let rows_above = if count >= h { 0 } else { (h - count) / 2 };
    let top_pos = step_pos_backward(VisualPos::new(target, 0), rows_above, get_row_count);
    clamp_wrapped_scroll_state(
        WrappedScrollState::with_top(target, top_pos),
        total_entries,
        h,
        get_row_count,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn visible_rows(
        state: WrappedScrollState,
        row_counts: &[i64],
        body_h: usize,
    ) -> Vec<(i64, i64)> {
        let mut out = Vec::new();
        let mut e = state.scroll_top;
        while (e as usize) < row_counts.len() && out.len() < body_h {
            let start_r = if e == state.scroll_top {
                state.scroll_row_offset
            } else {
                0
            };
            let mut r = start_r;
            while r < row_counts[e as usize] && out.len() < body_h {
                out.push((e, r));
                r += 1;
            }
            e += 1;
        }
        out
    }

    fn st(selected_index: i64, scroll_top: i64, scroll_row_offset: i64) -> WrappedScrollState {
        WrappedScrollState {
            selected_index,
            scroll_top,
            scroll_row_offset,
        }
    }

    #[test]
    fn keeps_all_wrapped_lines_visible_scrolling_down() {
        let rc = vec![3; 10];
        let f = |i: i64| rc[i as usize];
        let state = step_wrapped_scroll(st(2, 0, 0), 1, 10, 10, &f);
        assert_eq!(state.selected_index, 3);
        let rows = visible_rows(state, &rc, 10);
        assert_eq!(rows.len(), 10);
        assert_eq!(rows[7..], [(3, 0), (3, 1), (3, 2)]);
        assert_eq!((state.scroll_top, state.scroll_row_offset), (0, 2));
    }

    #[test]
    fn keeps_all_wrapped_lines_visible_scrolling_up() {
        let rc = vec![3; 10];
        let f = |i: i64| rc[i as usize];
        let state = step_wrapped_scroll(st(1, 0, 2), -1, 10, 10, &f);
        assert_eq!(state, st(0, 0, 0));
        let rows = visible_rows(state, &rc, 10);
        assert_eq!(rows[..3], [(0, 0), (0, 1), (0, 2)]);
    }

    #[test]
    fn scrolls_through_tall_entry_before_advancing_down() {
        let rc = [2, 8, 2];
        let f = |i: i64| rc[i as usize];
        let mut state = step_wrapped_scroll(st(0, 0, 0), 1, 3, 5, &f);
        assert_eq!(state, st(1, 1, 0));
        for expected in [1, 2, 3] {
            state = step_wrapped_scroll(state, 1, 3, 5, &f);
            assert_eq!(state, st(1, 1, expected));
        }
        assert_eq!(*visible_rows(state, &rc, 5).last().unwrap(), (1, 7));
        state = step_wrapped_scroll(state, 1, 3, 5, &f);
        assert_eq!(state.selected_index, 2);
        let rows = visible_rows(state, &rc, 5);
        assert_eq!(rows[rows.len() - 2..], [(2, 0), (2, 1)]);
    }

    #[test]
    fn scrolls_through_tall_entry_upward_before_moving_to_previous() {
        let rc = [2, 8, 2];
        let f = |i: i64| rc[i as usize];
        let bottom = compute_wrapped_bottom_top_pos(3, 5, &f);
        let mut state =
            step_wrapped_scroll(st(2, bottom.entry_idx, bottom.row_offset), -1, 3, 5, &f);
        assert_eq!(state, st(1, 1, 3));
        for expected in [2, 1, 0] {
            state = step_wrapped_scroll(state, -1, 3, 5, &f);
            assert_eq!(state, st(1, 1, expected));
        }
        state = step_wrapped_scroll(state, -1, 3, 5, &f);
        assert_eq!(state, st(0, 0, 0));
    }

    #[test]
    fn reports_wrapped_bottom_only_when_final_row_visible() {
        let rc = [2, 10];
        let f = |i: i64| rc[i as usize];
        let mut state = step_wrapped_scroll(st(0, 0, 0), 1, 2, 4, &f);
        assert_eq!((state.selected_index, state.scroll_row_offset), (1, 0));
        assert!(!is_at_wrapped_bottom(state, 2, 4, &f));
        state = scroll_wrapped(state, 5, 2, 4, &f);
        assert_eq!((state.selected_index, state.scroll_row_offset), (1, 5));
        assert!(!is_at_wrapped_bottom(state, 2, 4, &f));
        state = step_wrapped_scroll(state, 1, 2, 4, &f);
        assert_eq!((state.selected_index, state.scroll_row_offset), (1, 6));
        assert!(is_at_wrapped_bottom(state, 2, 4, &f));
    }

    #[test]
    fn handles_large_buffers() {
        let rc = vec![3; 397];
        let f = |i: i64| rc[i as usize];
        let bottom = compute_wrapped_bottom_top_pos(397, 35, &f);
        assert_eq!((bottom.entry_idx, bottom.row_offset), (385, 1));
        let mut state = scroll_wrapped(
            st(396, bottom.entry_idx, bottom.row_offset),
            -10,
            397,
            35,
            &f,
        );
        assert_eq!(state.selected_index, 386);
        state = step_wrapped_scroll(state, 1, 397, 35, &f);
        assert_eq!(state.selected_index, 387);
        let rows = visible_rows(state, &rc, 35);
        assert_eq!(rows.iter().filter(|(e, _)| *e == 387).count(), 3);
    }

    #[test]
    fn ensure_selected_visible_preserves_mid_entry_scroll() {
        let rc = [2, 12, 2];
        let f = |i: i64| rc[i as usize];
        let mid = st(1, 1, 4);
        assert_eq!(
            ensure_selected_visible_in_wrapped_window(mid, 3, 5, &f),
            mid
        );
        let recovered = ensure_selected_visible_in_wrapped_window(st(2, 0, 0), 3, 5, &f);
        assert_eq!(*visible_rows(recovered, &rc, 5).last().unwrap(), (2, 1));
    }

    #[test]
    fn centers_short_entries_and_top_aligns_tall_entries() {
        let rc = [2, 2, 2, 2, 10, 2, 2];
        let f = |i: i64| rc[i as usize];
        let short = center_wrapped_entry(3, 7, 6, &f);
        assert_eq!(short.selected_index, 3);
        assert_eq!(
            visible_rows(short, &rc, 6)
                .iter()
                .filter(|(e, _)| *e == 3)
                .count(),
            2
        );
        assert_eq!(center_wrapped_entry(4, 7, 6, &f), st(4, 4, 0));
    }

    #[test]
    fn disables_auto_follow_when_scrolling_away_from_bottom() {
        assert!(!next_auto_follow_after_scroll(-1, true, false));
        assert!(!next_auto_follow_after_scroll(-3, false, false));
        assert!(!next_auto_follow_after_scroll(1, false, false));
        assert!(!next_auto_follow_after_scroll(3, false, false));
        assert!(next_auto_follow_after_scroll(1, true, false));
        assert!(!next_auto_follow_after_scroll(1, true, true));

        let next = scroll_unwrapped(10, 80, 1, 100, 20);
        assert_eq!(
            (next.selected_index, next.scroll_top, next.is_at_bottom),
            (11, 11, false)
        );
        assert!(!next_auto_follow_after_scroll(1, next.is_at_bottom, false));
    }
}
