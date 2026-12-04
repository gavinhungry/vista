//! GNOME-style "natural" layout, after `UnalignedLayoutStrategy` in
//! gnome-shell: windows are packed into balanced rows that keep their aspect
//! ratios, and the row count that gives the largest scale wins.

use crate::enumerate::Rect;

/// Lays out windows, given their current screen rects, inside `area`,
/// keeping at least `gap` pixels between slots. Returns one slot per
/// window, in the same order. Windows are never scaled above 1.0.
pub fn layout(items: &[Rect], area: Rect, gap: i32) -> Vec<Rect> {
  if items.is_empty() || area.width() <= 0 || area.height() <= 0 {
    return Vec::new();
  }

  let mut best: Option<(f64, Vec<Vec<usize>>)> = None;
  for num_rows in 1..=items.len() {
    let rows = fill_rows(items, num_rows);
    let scale = fit_scale(items, &rows, area, gap);
    // Strictly better only, so ties keep the smaller row count.
    if best.as_ref().is_none_or(|(s, _)| scale > *s + 1e-9) {
      best = Some((scale, rows));
    }
  }
  let (scale, rows) = best.unwrap();
  place(items, &rows, scale.min(1.0), area, gap)
}

/// Splits windows into `num_rows` rows of roughly equal total width, taking
/// them top to bottom by their current vertical centre, then orders each row
/// left to right by horizontal centre.
fn fill_rows(items: &[Rect], num_rows: usize) -> Vec<Vec<usize>> {
  let mut order: Vec<usize> = (0..items.len()).collect();
  order.sort_by_key(|&i| items[i].top + items[i].bottom);

  let total_width: f64 = items.iter().map(|it| it.width() as f64).sum();
  let ideal = total_width / num_rows as f64;

  let mut rows: Vec<Vec<usize>> = vec![Vec::new(); num_rows];
  let mut row = 0;
  let mut row_width = 0.0;
  for &i in &order {
    let w = items[i].width() as f64;
    // Start the next row if adding this window would overshoot the ideal
    // width by more than leaving the row short.
    if !rows[row].is_empty() && row + 1 < num_rows && row_width + w - ideal > ideal - row_width {
      row += 1;
      row_width = 0.0;
    }
    rows[row].push(i);
    row_width += w;
  }
  rows.retain(|r| !r.is_empty());
  for r in &mut rows {
    r.sort_by_key(|&i| items[i].left + items[i].right);
  }
  rows
}

fn row_height(items: &[Rect], row: &[usize]) -> f64 {
  row.iter().map(|&i| items[i].height()).max().unwrap_or(0) as f64
}

/// The largest scale at which every row fits the area, gaps included.
fn fit_scale(items: &[Rect], rows: &[Vec<usize>], area: Rect, gap: i32) -> f64 {
  let gap = gap as f64;
  let mut scale = f64::INFINITY;
  for row in rows {
    let width: f64 = row.iter().map(|&i| items[i].width() as f64).sum();
    let avail = area.width() as f64 - gap * (row.len() - 1) as f64;
    scale = scale.min(avail / width);
  }
  let height: f64 = rows.iter().map(|r| row_height(items, r)).sum();
  let avail = area.height() as f64 - gap * (rows.len() - 1) as f64;
  scale.min(avail / height).max(0.0)
}

fn place(items: &[Rect], rows: &[Vec<usize>], scale: f64, area: Rect, gap: i32) -> Vec<Rect> {
  let gap = gap as f64;
  let mut slots = vec![Rect::default(); items.len()];
  let heights: Vec<f64> = rows.iter().map(|r| row_height(items, r) * scale).collect();
  let total_height = heights.iter().sum::<f64>() + gap * (rows.len() - 1) as f64;
  let mut y = area.top as f64 + (area.height() as f64 - total_height) / 2.0;

  for (row, h) in rows.iter().zip(&heights) {
    let width = row
      .iter()
      .map(|&i| items[i].width() as f64 * scale)
      .sum::<f64>()
      + gap * (row.len() - 1) as f64;
    let mut x = area.left as f64 + (area.width() as f64 - width) / 2.0;
    for &i in row {
      let w = items[i].width() as f64 * scale;
      let ih = items[i].height() as f64 * scale;
      let top = y + (h - ih) / 2.0;
      slots[i] = Rect {
        left: x.round() as i32,
        top: top.round() as i32,
        right: (x + w).round() as i32,
        bottom: (top + ih).round() as i32,
      };
      x += w + gap;
    }
    y += h + gap;
  }
  slots
}

#[cfg(test)]
mod tests {
  use super::*;

  fn item(left: i32, top: i32, w: i32, h: i32) -> Rect {
    Rect {
      left,
      top,
      right: left + w,
      bottom: top + h,
    }
  }

  const AREA: Rect = Rect {
    left: 0,
    top: 0,
    right: 3440,
    bottom: 1440,
  };

  fn overlaps(a: &Rect, b: &Rect) -> bool {
    a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom
  }

  #[test]
  fn empty() {
    assert!(layout(&[], AREA, 32).is_empty());
  }

  #[test]
  fn small_window_is_not_upscaled() {
    let slots = layout(&[item(10, 10, 400, 300)], AREA, 32);
    assert_eq!(slots[0].width(), 400);
    assert_eq!(slots[0].height(), 300);
    // Centred.
    assert_eq!(slots[0].left, (3440 - 400) / 2);
    assert_eq!(slots[0].top, (1440 - 300) / 2);
  }

  #[test]
  fn slots_fit_and_do_not_overlap() {
    let items = [
      item(8, 8, 1711, 1376),
      item(2584, 8, 848, 1376),
      item(1727, 8, 849, 1376),
      item(429, 116, 1595, 1140),
      item(100, 100, 800, 600),
      item(900, 700, 1200, 700),
    ];
    let slots = layout(&items, AREA, 32);
    assert_eq!(slots.len(), items.len());
    for (i, a) in slots.iter().enumerate() {
      assert!(a.left >= AREA.left && a.right <= AREA.right, "{a:?}");
      assert!(a.top >= AREA.top && a.bottom <= AREA.bottom, "{a:?}");
      for b in &slots[i + 1..] {
        assert!(!overlaps(a, b), "{a:?} overlaps {b:?}");
      }
    }
  }

  #[test]
  fn aspect_ratio_is_kept() {
    let items = [item(0, 0, 1600, 900), item(1600, 0, 900, 1200)];
    let slots = layout(&items, AREA, 32);
    for (it, s) in items.iter().zip(&slots) {
      let want = it.width() as f64 / it.height() as f64;
      let got = s.width() as f64 / s.height() as f64;
      assert!((want - got).abs() < 0.01, "{want} vs {got}");
    }
  }

  #[test]
  fn row_order_follows_screen_position() {
    // Side by side on screen: should stay left-to-right in one row.
    let items = [item(1700, 0, 1700, 1400), item(0, 0, 1700, 1400)];
    let slots = layout(&items, AREA, 32);
    assert_eq!(slots[0].top, slots[1].top);
    assert!(slots[1].left < slots[0].left);
  }

  #[test]
  fn many_windows_use_several_rows() {
    let items: Vec<Rect> = (0..9).map(|i| item(i * 50, i * 50, 1600, 1000)).collect();
    let slots = layout(&items, AREA, 32);
    let mut tops: Vec<i32> = slots.iter().map(|s| s.top).collect();
    tops.sort();
    tops.dedup();
    assert!(tops.len() > 1);
  }
}
