use crate::types::LayoutMode;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    /// 1-based column
    pub x: i32,
    /// 1-based row
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// Compute screen rectangles for N panes within the viewport area (below top bar, above footer).
pub fn compute_pane_rects(
    count: usize,
    area: Rect,
    mode: LayoutMode,
    zoomed_index: Option<usize>,
) -> Vec<Option<Rect>> {
    if count == 0 {
        return Vec::new();
    }

    if let Some(z) = zoomed_index
        && z < count
    {
        return (0..count).map(|idx| (idx == z).then_some(area)).collect();
    }

    if count == 1 {
        return vec![Some(area)];
    }

    let n = count as i32;
    match mode {
        LayoutMode::Vertical => {
            let base_width = area.width / n;
            let mut remainder = area.width - base_width * n;
            let mut cur_x = area.x;
            (0..count)
                .map(|_| {
                    let w = base_width + i32::from(remainder > 0);
                    if remainder > 0 {
                        remainder -= 1;
                    }
                    let rect = Rect {
                        x: cur_x,
                        y: area.y,
                        width: w,
                        height: area.height,
                    };
                    cur_x += w;
                    Some(rect)
                })
                .collect()
        }
        LayoutMode::Horizontal => {
            let base_height = area.height / n;
            let mut remainder = area.height - base_height * n;
            let mut cur_y = area.y;
            (0..count)
                .map(|_| {
                    let h = base_height + i32::from(remainder > 0);
                    if remainder > 0 {
                        remainder -= 1;
                    }
                    let rect = Rect {
                        x: area.x,
                        y: cur_y,
                        width: area.width,
                        height: h,
                    };
                    cur_y += h;
                    Some(rect)
                })
                .collect()
        }
        LayoutMode::Grid => {
            // Grid layout: ceil(sqrt(count)) columns, rows as needed
            let cols = (count as f64).sqrt().ceil() as usize;
            let rows = count.div_ceil(cols);
            let mut rects = Vec::with_capacity(count);

            let base_h = area.height / rows as i32;
            let mut rem_h = area.height - base_h * rows as i32;
            let mut cur_y = area.y;
            let mut idx = 0;
            for _ in 0..rows {
                let h = base_h + i32::from(rem_h > 0);
                if rem_h > 0 {
                    rem_h -= 1;
                }
                let items_in_row = cols.min(count - idx) as i32;
                let base_w = area.width / items_in_row;
                let mut rem_w = area.width - base_w * items_in_row;
                let mut cur_x = area.x;
                for _ in 0..items_in_row {
                    let w = base_w + i32::from(rem_w > 0);
                    if rem_w > 0 {
                        rem_w -= 1;
                    }
                    rects.push(Some(Rect {
                        x: cur_x,
                        y: cur_y,
                        width: w,
                        height: h,
                    }));
                    cur_x += w;
                    idx += 1;
                }
                cur_y += h;
            }
            rects
        }
    }
}

pub fn point_in_rect(x: i32, y: i32, rect: Option<&Rect>) -> bool {
    match rect {
        None => false,
        Some(r) => x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: Rect = Rect {
        x: 1,
        y: 2,
        width: 100,
        height: 40,
    };

    #[test]
    fn splits_vertically_across_columns_covering_exact_width() {
        let rects = compute_pane_rects(3, AREA, LayoutMode::Vertical, None);
        assert_eq!(rects.len(), 3);
        let r: Vec<Rect> = rects.into_iter().flatten().collect();
        assert_eq!(r.iter().map(|r| r.width).sum::<i32>(), 100);
        assert_eq!(r[0].x, 1);
        assert_eq!(r[1].x, 1 + r[0].width);
        assert_eq!(r[2].x, 1 + r[0].width + r[1].width);
    }

    #[test]
    fn splits_horizontally_across_rows_covering_exact_height() {
        let rects = compute_pane_rects(3, AREA, LayoutMode::Horizontal, None);
        assert_eq!(rects.iter().flatten().map(|r| r.height).sum::<i32>(), 40);
    }

    #[test]
    fn computes_2x2_grid_for_4_panes() {
        let rects = compute_pane_rects(4, AREA, LayoutMode::Grid, None);
        let mk = |x, y| {
            Some(Rect {
                x,
                y,
                width: 50,
                height: 20,
            })
        };
        assert_eq!(rects, vec![mk(1, 2), mk(51, 2), mk(1, 22), mk(51, 22)]);
    }

    #[test]
    fn maximizes_zoomed_pane_and_hides_others() {
        let rects = compute_pane_rects(3, AREA, LayoutMode::Vertical, Some(1));
        assert_eq!(rects[0], None);
        assert_eq!(rects[1], Some(AREA));
        assert_eq!(rects[2], None);
        assert!(point_in_rect(10, 10, rects[1].as_ref()));
        assert!(!point_in_rect(10, 10, rects[0].as_ref()));
    }
}
