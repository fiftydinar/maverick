//! Layout.
//!
//! Two modes, one per workspace, switched at runtime. Stacking leaves every
//! window where the client or the user put it; tiling computes every position
//! from the work area. Both return the same thing — a list of placements — so
//! the code that moves windows never branches on the mode.

use crate::client::Client;
use crate::config::{Config, LayoutMode};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: i16,
    pub y: i16,
    pub width: u16,
    pub height: u16,
}

impl Rect {
    pub fn right(&self) -> i32 {
        i32::from(self.x) + i32::from(self.width)
    }

    pub fn bottom(&self) -> i32 {
        i32::from(self.y) + i32::from(self.height)
    }
}

/// One decision: put `window` at `rect`. The rect is the *frame* rect; the
/// client inside it is offset by the decoration metrics by the caller.
#[derive(Debug, Clone, Copy)]
pub struct Placement {
    pub window: u32,
    pub rect: Rect,
}

/// Lay out the tileable clients of one workspace.
pub fn arrange(
    config: &Config,
    mode: LayoutMode,
    work_area: Rect,
    clients: &[&Client],
) -> Vec<Placement> {
    match mode {
        LayoutMode::Stacking => stacking(config, work_area, clients),
        LayoutMode::Tiling => tiling(config, work_area, clients),
    }
}

fn stacking(config: &Config, work_area: Rect, clients: &[&Client]) -> Vec<Placement> {
    let mut placements = Vec::with_capacity(clients.len());

    for client in clients {
        // Fullscreen and maximized windows are handled before the layout runs;
        // here the client's own geometry wins, clamped to the work area.
        let (mut width, mut height) = (u32::from(client.width), u32::from(client.height));
        (width, height) = client.hints.apply(width, height);

        let mut rect = Rect {
            x: client.x,
            y: client.y,
            width: width as u16,
            height: height as u16,
        };

        if config.layouts.stacking.clamp_to_work_area {
            let max_w = work_area.width.saturating_sub(config.general.outer_gap * 2);
            let max_h = work_area
                .height
                .saturating_sub(config.general.outer_gap * 2);

            rect.width = rect.width.min(max_w.max(1));
            rect.height = rect.height.min(max_h.max(1));

            let min_x = work_area.x + config.general.outer_gap as i16;
            let min_y = work_area.y + config.general.outer_gap as i16;
            let max_x =
                work_area.right() - i32::from(rect.width) - i32::from(config.general.outer_gap);
            let max_y =
                work_area.bottom() - i32::from(rect.height) - i32::from(config.general.outer_gap);

            rect.x = i32::from(rect.x).clamp(i32::from(min_x), max_x.max(i32::from(min_x))) as i16;
            rect.y = i32::from(rect.y).clamp(i32::from(min_y), max_y.max(i32::from(min_y))) as i16;
        }

        placements.push(Placement {
            window: client.window,
            rect,
        });
    }

    placements
}

fn tiling(config: &Config, work_area: Rect, clients: &[&Client]) -> Vec<Placement> {
    let gap = i32::from(config.general.inner_gap);
    let outer = i32::from(config.general.outer_gap);

    let area = Rect {
        x: work_area.x + outer as i16,
        y: work_area.y + outer as i16,
        width: work_area.width.saturating_sub((outer * 2) as u16),
        height: work_area.height.saturating_sub((outer * 2) as u16),
    };

    let windows: Vec<&&Client> = clients.iter().filter(|client| client.tiles()).collect();
    if windows.is_empty() {
        return Vec::new();
    }

    if windows.len() == 1 {
        return vec![Placement {
            window: windows[0].window,
            rect: area,
        }];
    }

    let master_count = usize::from(config.layouts.tiling.master_count.max(1));
    let master_count = master_count.min(windows.len());
    let ratio = config.layouts.tiling.master_ratio.clamp(0.1, 0.9);

    let master_width = ((i32::from(area.width) - gap) as f32 * ratio) as i32;
    let stack_width = i32::from(area.width) - gap - master_width;

    let mut placements = Vec::with_capacity(windows.len());

    // Master column.
    let master_height =
        (i32::from(area.height) - gap * (master_count as i32 - 1)) / master_count as i32;
    for (index, client) in windows.iter().take(master_count).enumerate() {
        let height = if index + 1 == master_count {
            // The last one takes the remainder so rounding never leaves a seam.
            area.bottom() - (i32::from(area.y) + index as i32 * (master_height + gap))
        } else {
            master_height
        };

        placements.push(Placement {
            window: client.window,
            rect: Rect {
                x: area.x,
                y: (i32::from(area.y) + index as i32 * (master_height + gap)) as i16,
                width: master_width.max(1) as u16,
                height: height.max(1) as u16,
            },
        });
    }

    // Stack column.
    let stack_count = windows.len() - master_count;
    if stack_count == 0 {
        return placements;
    }

    let stack_height =
        (i32::from(area.height) - gap * (stack_count as i32 - 1)) / stack_count as i32;
    let stack_x = area.x + master_width as i16 + gap as i16;

    for (index, client) in windows.iter().skip(master_count).enumerate() {
        let height = if index + 1 == stack_count {
            area.bottom() - (i32::from(area.y) + index as i32 * (stack_height + gap))
        } else {
            stack_height
        };

        placements.push(Placement {
            window: client.window,
            rect: Rect {
                x: stack_x,
                y: (i32::from(area.y) + index as i32 * (stack_height + gap)) as i16,
                width: stack_width.max(1) as u16,
                height: height.max(1) as u16,
            },
        });
    }

    placements
}
