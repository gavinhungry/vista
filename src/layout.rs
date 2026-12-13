//! Natural layout based on GNOME Shell's UnalignedLayoutStrategy. Fit balanced
//! rows in both orientations and keep the winning lines for navigation.

use crate::enumerate::Rect;

#[derive(Default)]
pub struct Layout {
  /// Destinations stay in input order, independent of traversal or Z order.
  pub slots: Vec<Rect>,
  lines: Vec<Vec<usize>>,
  columns: bool,
}

struct Fit {
  scale: f64,
  rows: Vec<Vec<usize>>,
}

impl Fit {
  // Don't rearrange windows for a marginal gain or for unused space beyond 1:1.
  fn improves(&self, other: &Self) -> bool {
    self.scale.min(1.0) > other.scale.min(1.0) * 1.02
  }
}

fn transpose(r: Rect) -> Rect {
  Rect {
    left: r.top,
    top: r.left,
    right: r.bottom,
    bottom: r.right,
  }
}

pub fn layout(items: &[Rect], area: Rect, mut gap: i32) -> Layout {
  if items.is_empty() || area.width() <= 0 || area.height() <= 0 {
    return Layout::default();
  }
  loop {
    let result = fit_layout(items, area, gap);
    // On crowded, high-DPI displays the gaps alone can consume the grid.
    if gap == 0 || result.slots.iter().all(|r| r.width() > 0 && r.height() > 0) {
      return result;
    }
    gap /= 2;
  }
}

fn fit_layout(items: &[Rect], area: Rect, gap: i32) -> Layout {
  let fit = fit_rows(items, area, gap);
  if items.len() >= 3 && fit.scale < 1.0 {
    let transposed: Vec<_> = items.iter().copied().map(transpose).collect();
    let candidate = fit_rows(&transposed, transpose(area), gap);
    if candidate.improves(&fit) {
      return place(&transposed, candidate, transpose(area), gap, true);
    }
  }
  place(items, fit, area, gap, false)
}

fn fit_rows(items: &[Rect], area: Rect, gap: i32) -> Fit {
  let total_width = items.iter().map(|it| it.width() as f64).sum();
  let search = |order: &[usize]| {
    let mut best = Fit {
      scale: -1.0,
      rows: Vec::new(),
    };
    for count in 1..=items.len() {
      let rows = fill_rows(items, order, total_width, count);
      let scale = fit_scale(items, &rows, area, gap);
      if scale > best.scale + 1e-9 {
        best = Fit { scale, rows };
      }
    }
    best
  };
  let centre = |i: usize| items[i].top + items[i].bottom;
  let mut order: Vec<_> = (0..items.len()).collect();
  order.sort_by_key(|&i| centre(i));
  let best = search(&order);
  if items.len() >= 3 && best.scale < 1.0 {
    // Group similar heights, then restore the lines' original screen order.
    order.sort_by_key(|&i| std::cmp::Reverse(items[i].height()));
    let mut alternative = search(&order);
    if alternative.improves(&best) {
      let mean =
        |row: &[usize]| row.iter().map(|&i| centre(i) as f64).sum::<f64>() / row.len() as f64;
      alternative.rows.sort_by(|a, b| mean(a).total_cmp(&mean(b)));
      return alternative;
    }
  }
  best
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Direction {
  Left,
  Right,
  Up,
  Down,
}

impl Layout {
  pub fn cycle(&self, current: Option<usize>, backwards: bool) -> Option<usize> {
    fn advance(
      mut order: impl Iterator<Item = usize> + Clone,
      current: Option<usize>,
    ) -> Option<usize> {
      let first = order.clone().next();
      if let Some(i) = current {
        order.find(|&item| item == i);
        return order.next().or(first);
      }
      first
    }
    let order = self.lines.iter().flatten().copied();
    if backwards {
      advance(order.rev(), current)
    } else {
      advance(order, current)
    }
  }

  /// Enter from search at the nearest top-facing slot, breaking ties to the left.
  pub fn entry_point(&self, area: Rect) -> Option<usize> {
    let distance = |&i: &usize| {
      let r = self.slots[i];
      (r.left + r.right - area.left - area.right).abs()
    };
    if self.columns {
      self.lines.iter().map(|line| line[0]).min_by_key(distance)
    } else {
      self.lines.first()?.iter().copied().min_by_key(distance)
    }
  }

  pub fn neighbour(&self, from: usize, direction: Direction) -> Option<usize> {
    use Direction::*;
    let line = self.lines.iter().position(|line| line.contains(&from))?;
    let forward = matches!(direction, Right | Down);
    let step = if forward { 1 } else { -1 };
    let horizontal = matches!(direction, Left | Right);
    if horizontal != self.columns {
      let members = &self.lines[line];
      let pos = members.iter().position(|&i| i == from)?;
      return members.get(pos.checked_add_signed(step)?).copied();
    }
    // Compare adjacent lines as rows, transposing left/right moves. Prefer
    // overlap, then aligned centres, then closer facing edges, then visual order.
    let adjacent = self.lines.get(line.checked_add_signed(step)?)?;
    let rect = |i: usize| {
      if horizontal {
        transpose(self.slots[i])
      } else {
        self.slots[i]
      }
    };
    let a = rect(from);
    adjacent.iter().copied().min_by_key(|&i| {
      let b = rect(i);
      let separate = a.right <= b.left || b.right <= a.left;
      let gap = if forward {
        b.top - a.bottom
      } else {
        a.top - b.bottom
      };
      (separate, (a.left + a.right - b.left - b.right).abs(), gap)
    })
  }
}

/// Split the supplied order into rows of roughly equal total width.
fn fill_rows(
  items: &[Rect],
  order: &[usize],
  total_width: f64,
  num_rows: usize,
) -> Vec<Vec<usize>> {
  let ideal = total_width / num_rows as f64;

  let mut rows: Vec<Vec<usize>> = vec![Vec::new(); num_rows];
  let mut row = 0;
  let mut row_width = 0.0;
  for &i in order {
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

fn place(items: &[Rect], fit: Fit, area: Rect, gap: i32, columns: bool) -> Layout {
  let scale = fit.scale.min(1.0);
  let mut rows = fit.rows;
  for row in &mut rows {
    row.sort_by_key(|&i| items[i].left + items[i].right);
  }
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
      let dest = Rect {
        left: x.round() as i32,
        top: top.round() as i32,
        right: (x + w).round() as i32,
        bottom: (top + ih).round() as i32,
      };
      slots[i] = if columns { transpose(dest) } else { dest };
      x += w + gap;
    }
    y += h + gap;
  }
  Layout {
    slots,
    lines: rows,
    columns,
  }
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
    assert!(layout(&[], AREA, 32).slots.is_empty());
    let invalid = layout(&[item(0, 0, 800, 600)], Rect::default(), 24);
    assert_eq!(invalid.cycle(None, true), None);
    assert_eq!(invalid.entry_point(AREA), None);
    assert_eq!(invalid.neighbour(0, Direction::Down), None);
  }

  #[test]
  fn ultrawide_stack_and_navigation() {
    use Direction::*;
    let area = item(48, 72, 3344, 1320);
    let items = [
      item(1800, 720, 1100, 640),
      item(0, 0, 2400, 1350),
      item(400, 0, 1100, 640),
    ];
    let grid = layout(&items, area, 24);
    assert!(grid.columns);
    assert_eq!(grid.lines, [vec![1], vec![2, 0]]);
    let [c, a, b] = grid.slots[..] else { panic!() };
    assert!(a.width() > 2270 && c.width() > 1040);
    assert!(a.left >= area.left && a.top >= area.top && a.bottom <= area.bottom);
    assert!(a.right + 24 <= b.left && b.left == c.left && c.right <= area.right);
    assert!(b.bottom + 24 <= c.top);
    assert_eq!(grid.entry_point(area), Some(1));
    assert_eq!(grid.neighbour(1, Right), Some(2));
    assert_eq!(grid.neighbour(2, Down), Some(0));
    assert_eq!(grid.neighbour(0, Up), Some(2));
    assert_eq!(grid.neighbour(2, Left), Some(1));
    assert_eq!(grid.neighbour(0, Left), Some(1));
    assert_eq!(grid.neighbour(2, Up), None);
    assert_eq!(grid.neighbour(1, Down), None);
    for (current, next) in [(1, 2), (2, 0), (0, 1)] {
      assert_eq!(grid.cycle(Some(current), false), Some(next));
      assert_eq!(grid.cycle(Some(next), true), Some(current));
    }
  }

  #[test]
  fn cross_line_moves_prefer_aligned_centres_over_nearer_edges() {
    use Direction::*;
    let mut grid = Layout {
      slots: vec![
        item(0, 0, 500, 800),
        item(624, 0, 300, 500),
        item(524, 524, 500, 276),
      ],
      lines: vec![vec![0], vec![1, 2]],
      columns: true,
    };
    // The wider preview is 100 px closer, but its centre is farther off axis.
    assert_eq!(grid.neighbour(0, Right), Some(1));
    for r in &mut grid.slots {
      (r.top, r.bottom) = (800 - r.bottom, 800 - r.top);
    }
    grid.lines[1].reverse();
    assert_eq!(grid.neighbour(0, Right), Some(1));

    for r in &mut grid.slots {
      *r = transpose(*r);
    }
    grid.columns = false;
    assert_eq!(grid.neighbour(0, Down), Some(1));
    for r in &mut grid.slots {
      (r.top, r.bottom) = (1024 - r.bottom, 1024 - r.top);
    }
    grid.lines.reverse();
    assert_eq!(grid.neighbour(0, Up), Some(1));
    for r in &mut grid.slots {
      *r = transpose(*r);
    }
    grid.columns = true;
    assert_eq!(grid.neighbour(0, Left), Some(1));
  }

  #[test]
  fn cross_line_overlap_and_tie_breaks() {
    let mut grid = Layout {
      slots: vec![
        item(0, 0, 500, 800),
        item(624, 0, 300, 388),
        item(524, 412, 500, 388),
      ],
      lines: vec![vec![0], vec![1, 2]],
      columns: true,
    };
    // Equally aligned: first prefer the closer edge, then the upper preview.
    assert_eq!(grid.neighbour(0, Direction::Right), Some(2));
    grid.slots[1] = item(524, 0, 500, 388);
    assert_eq!(grid.neighbour(0, Direction::Right), Some(1));

    // A touching edge loses to actual overlap even with a closer centre.
    grid.slots = vec![
      item(0, 190, 500, 20),
      item(524, 0, 500, 190),
      item(524, 200, 500, 600),
    ];
    assert_eq!(grid.neighbour(0, Direction::Right), Some(2));
  }

  #[test]
  fn mirrored_stack() {
    let items = [
      item(1100, 0, 2400, 1350),
      item(0, 690, 1100, 640),
      item(0, 0, 1100, 640),
    ];
    let grid = layout(&items, item(0, 0, 3344, 1320), 24);
    assert!(grid.columns);
    assert_eq!(grid.lines, [vec![2, 1], vec![0]]);
  }

  #[test]
  fn portrait_groups_short_windows() {
    let items = [
      item(0, 0, 1350, 2400),
      item(720, 1800, 640, 1100),
      item(0, 400, 640, 1100),
    ];
    let grid = layout(&items, item(0, 0, 1320, 3344), 24);
    assert!(!grid.columns);
    assert_eq!(grid.lines, [vec![0], vec![2, 1]]);
    assert!(grid.slots[0].height() > 2270);
  }

  #[test]
  fn marginal_gain_keeps_rows() {
    let items = [
      item(0, 0, 2400, 1350),
      item(2300, 0, 500, 600),
      item(2300, 640, 500, 600),
    ];
    let grid = layout(&items, item(0, 0, 3414, 1380), 24);
    assert!(!grid.columns);
    assert_eq!(grid.lines, [vec![0, 1, 2]]);
  }

  #[test]
  fn crowded_grid_reduces_spacing_before_previews_disappear() {
    let area = item(0, 0, 200, 200);
    let grid = layout(&[item(0, 0, 800, 600); 100], area, 48);
    assert_eq!(grid.slots.len(), 100);
    for (i, r) in grid.slots.iter().enumerate() {
      assert!(r.width() > 0 && r.height() > 0);
      assert!(r.left >= 0 && r.top >= 0 && r.right <= 200 && r.bottom <= 200);
      assert!(!grid.slots[i + 1..].iter().any(|other| overlaps(r, other)));
    }
  }

  #[test]
  fn small_window_is_not_upscaled() {
    let slots = layout(&[item(10, 10, 400, 300)], AREA, 32).slots;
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
    let slots = layout(&items, AREA, 32).slots;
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
    let slots = layout(&items, AREA, 32).slots;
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
    let slots = layout(&items, AREA, 32).slots;
    assert_eq!(slots[0].top, slots[1].top);
    assert!(slots[1].left < slots[0].left);
  }

  #[test]
  fn many_windows_use_several_rows() {
    let items: Vec<Rect> = (0..9).map(|i| item(i * 50, i * 50, 1600, 1000)).collect();
    let slots = layout(&items, AREA, 32).slots;
    let mut tops: Vec<i32> = slots.iter().map(|s| s.top).collect();
    tops.sort();
    tops.dedup();
    assert!(tops.len() > 1);
  }
}
