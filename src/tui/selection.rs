#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CharSelection {
    pub pane_idx: usize,
    pub start_row: i32,
    pub start_col: i32,
    pub end_row: i32,
    pub end_col: i32,
    pub active: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NormalizedRange {
    pub start_row: i32,
    pub start_col: i32,
    pub end_row: i32,
    pub end_col: i32,
}

pub fn normalize_selection(
    start_row: i32,
    start_col: i32,
    end_row: i32,
    end_col: i32,
) -> NormalizedRange {
    if start_row < end_row || (start_row == end_row && start_col <= end_col) {
        NormalizedRange {
            start_row,
            start_col,
            end_row,
            end_col,
        }
    } else {
        NormalizedRange {
            start_row: end_row,
            start_col: end_col,
            end_row: start_row,
            end_col: start_col,
        }
    }
}

/// Extract selected text across visible pane rows.
/// Rows belonging to the same wrapped log entry are joined without inserting a newline,
/// so selecting a wrapped UUID or URL produces the exact unbroken string.
pub fn extract_selected_text(
    row_texts: &[String],
    row_entry_indices: &[Option<usize>],
    start_row: i32,
    start_col: i32,
    end_row: i32,
    end_col: i32,
) -> String {
    if row_texts.is_empty() {
        return String::new();
    }
    let last = row_texts.len() as i32 - 1;
    let norm = normalize_selection(start_row, start_col, end_row, end_col);
    let r_start = norm.start_row.clamp(0, last);
    let r_end = norm.end_row.clamp(0, last);

    let mut result = String::new();
    let mut prev_entry_idx: Option<usize> = None;

    for r in r_start..=r_end {
        let chars: Vec<char> = row_texts[r as usize].chars().collect();
        let len = chars.len() as i32;
        let lo = if r == r_start {
            norm.start_col.max(0)
        } else {
            0
        };
        let hi = if r == r_end {
            len.min(norm.end_col + 1)
        } else {
            len
        };
        let slice: String = if lo < hi {
            chars[lo as usize..hi as usize].iter().collect()
        } else {
            String::new()
        };

        let entry_idx = row_entry_indices.get(r as usize).copied().flatten();
        if r > r_start {
            if entry_idx.is_some() && entry_idx == prev_entry_idx {
                // Same wrapped log entry — join directly with no newline
                result.push_str(&slice);
            } else {
                result.push('\n');
                result.push_str(&slice);
            }
        } else {
            result = slice;
        }
        prev_entry_idx = entry_idx;
    }

    result
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenAtPosition {
    pub text: String,
    pub start_row: i32,
    pub start_col: i32,
    pub end_row: i32,
    pub end_col: i32,
}

fn is_token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

/// Expand a click at (row, col) to the surrounding token (e.g. a UUID, correlation ID, or word),
/// even if that token wraps across consecutive visible rows of the same log entry.
pub fn extract_token_at_position(
    row_texts: &[String],
    row_entry_indices: &[Option<usize>],
    row: i32,
    col: i32,
) -> Option<TokenAtPosition> {
    if row < 0 || row as usize >= row_texts.len() {
        return None;
    }
    let row = row as usize;
    let entry_idx = row_entry_indices.get(row).copied().flatten()?;
    let same = |r: usize| row_entry_indices.get(r).copied().flatten() == Some(entry_idx);

    // Find contiguous visible rows belonging to this same log entry
    let mut first_row = row;
    while first_row > 0 && same(first_row - 1) {
        first_row -= 1;
    }
    let mut last_row = row;
    while last_row < row_texts.len() - 1 && same(last_row + 1) {
        last_row += 1;
    }

    // Build flat text and row offset table: (row, start, len)
    let mut row_offsets: Vec<(usize, usize, usize)> = Vec::new();
    let mut flat: Vec<char> = Vec::new();
    for (r, text) in row_texts
        .iter()
        .enumerate()
        .take(last_row + 1)
        .skip(first_row)
    {
        let chars: Vec<char> = text.chars().collect();
        row_offsets.push((r, flat.len(), chars.len()));
        flat.extend(chars);
    }

    let &(_, clicked_start, clicked_len) = row_offsets.iter().find(|m| m.0 == row)?;
    if col < 0 || col as usize >= clicked_len {
        return None;
    }

    let flat_pos = clicked_start + col as usize;
    if !flat.get(flat_pos).copied().is_some_and(is_token_char) {
        return None;
    }

    let mut lo = flat_pos;
    while lo > 0 && is_token_char(flat[lo - 1]) {
        lo -= 1;
    }
    let mut hi = flat_pos;
    while hi < flat.len() - 1 && is_token_char(flat[hi + 1]) {
        hi += 1;
    }

    let map_offset = |offset: usize| -> (i32, i32) {
        for &(r, start, len) in &row_offsets {
            if offset >= start && offset < start + len {
                return (r as i32, (offset - start) as i32);
            }
        }
        let &(r, _, len) = row_offsets.last().expect("row offsets non-empty");
        (r as i32, len.saturating_sub(1) as i32)
    };

    let (start_row, start_col) = map_offset(lo);
    let (end_row, end_col) = map_offset(hi);

    Some(TokenAtPosition {
        text: flat[lo..=hi].iter().collect(),
        start_row,
        start_col,
        end_row,
        end_col,
    })
}

/// Get the highlighted column range [lo, hi] (inclusive) on a specific row, or None if not selected.
pub fn get_row_selection_columns(
    sel: Option<&CharSelection>,
    pane_idx: usize,
    row: i32,
    row_width: i32,
) -> Option<(i32, i32)> {
    let sel = sel?;
    if !sel.active || sel.pane_idx != pane_idx {
        return None;
    }
    let norm = normalize_selection(sel.start_row, sel.start_col, sel.end_row, sel.end_col);
    if row < norm.start_row || row > norm.end_row {
        return None;
    }
    let lo = if row == norm.start_row {
        norm.start_col.max(0)
    } else {
        0
    };
    let hi = if row == norm.end_row {
        (row_width - 1).min(norm.end_col)
    } else {
        row_width - 1
    };
    (lo <= hi).then_some((lo, hi))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn extracts_wrapped_uuid_without_inserting_newline() {
        let row_texts = rows(&[
            r#"{"correlation":"2a3aa080-ddff-4fe5-8"#,
            r#"cc8-a52f3d89ba53","service":"Laravel"}"#,
        ]);
        let idx = [Some(5), Some(5)];
        assert_eq!(
            extract_selected_text(&row_texts, &idx, 0, 16, 1, 15),
            "2a3aa080-ddff-4fe5-8cc8-a52f3d89ba53"
        );
        // Dragging backwards produces the exact same UUID
        assert_eq!(
            extract_selected_text(&row_texts, &idx, 1, 15, 0, 16),
            "2a3aa080-ddff-4fe5-8cc8-a52f3d89ba53"
        );
    }

    #[test]
    fn inserts_newline_across_different_entries() {
        let row_texts = rows(&["first log line", "second log line"]);
        assert_eq!(
            extract_selected_text(&row_texts, &[Some(1), Some(2)], 0, 6, 1, 5),
            "log line\nsecond"
        );
    }

    #[test]
    fn extracts_full_wrapped_uuid_on_double_click() {
        let row_texts = rows(&[
            r#"{"correlation":"2a3aa080-ddff-4fe5-8"#,
            r#"cc8-a52f3d89ba53","service":"Laravel"}"#,
        ]);
        let token = extract_token_at_position(&row_texts, &[Some(5), Some(5)], 1, 5).unwrap();
        assert_eq!(token.text, "2a3aa080-ddff-4fe5-8cc8-a52f3d89ba53");
        assert_eq!((token.start_row, token.start_col), (0, 16));
        assert_eq!((token.end_row, token.end_col), (1, 15));
    }

    #[test]
    fn computes_per_row_highlight_columns() {
        let sel = CharSelection {
            pane_idx: 1,
            start_row: 2,
            start_col: 10,
            end_row: 4,
            end_col: 5,
            active: true,
        };
        assert_eq!(
            get_row_selection_columns(Some(&sel), 1, 2, 40),
            Some((10, 39))
        );
        assert_eq!(
            get_row_selection_columns(Some(&sel), 1, 3, 40),
            Some((0, 39))
        );
        assert_eq!(
            get_row_selection_columns(Some(&sel), 1, 4, 40),
            Some((0, 5))
        );
        assert_eq!(get_row_selection_columns(Some(&sel), 0, 3, 40), None);
    }
}
