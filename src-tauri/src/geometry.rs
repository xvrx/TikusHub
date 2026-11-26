use crate::config::{HostScreenLayout, WhitelistedClient};
use crate::platform::ScreenBounds;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edge {
    Left,
    Right,
    Top,
    Bottom,
}

#[derive(Debug, Clone)]
pub struct EdgeTransition {
    pub client_id: String,
    pub edge: Edge,
    pub norm_x: f32,
    pub norm_y: f32,
}

const SNAP_TOLERANCE: f64 = 18.0;
pub const CANVAS_SCALE: f64 = 0.08; // Scales well even for ultrawide / multi-monitor setups

/// Given the host cursor position (in Windows/Linux virtual desktop coordinates),
/// checks if it hit an outer desktop border connected to an enabled & online client,
/// respecting dead-corner margins and multi-monitor negative offsets.
pub fn check_host_edge_transition(
    cursor_x: i32,
    cursor_y: i32,
    bounds: ScreenBounds,
    host: &HostScreenLayout,
    clients: &[WhitelistedClient],
    online_ids: &[String],
    default_dead_corner_px: u32,
) -> Option<EdgeTransition> {
    let hw = bounds.width as f64 * CANVAS_SCALE;
    let hh = bounds.height as f64 * CANVAS_SCALE;
    let hx = host.x;
    let hy = host.y;

    let min_x = bounds.x;
    let min_y = bounds.y;
    let max_x = bounds.x + bounds.width as i32 - 1;
    let max_y = bounds.y + bounds.height as i32 - 1;

    let hit_left = cursor_x <= min_x;
    let hit_right = cursor_x >= max_x;
    let hit_top = cursor_y <= min_y;
    let hit_bottom = cursor_y >= max_y;

    if !hit_left && !hit_right && !hit_top && !hit_bottom {
        return None;
    }

    let host_norm_x = ((cursor_x - min_x) as f64 / bounds.width.max(1) as f64).clamp(0.0, 1.0);
    let host_norm_y = ((cursor_y - min_y) as f64 / bounds.height.max(1) as f64).clamp(0.0, 1.0);

    for client in clients {
        if !client.enabled || !online_ids.contains(&client.id) {
            continue;
        }
        let cw = client.width as f64 * CANVAS_SCALE;
        let ch = client.height as f64 * CANVAS_SCALE;
        let cx = client.x;
        let cy = client.y;
        let dead_px = client.dead_corner_px.unwrap_or(default_dead_corner_px) as f64;

        // Client is to the RIGHT of Host
        if hit_right && (cx - (hx + hw)).abs() <= SNAP_TOLERANCE {
            let dead_y = dead_px / bounds.height.max(1) as f64;
            if host_norm_y >= dead_y && host_norm_y <= (1.0 - dead_y) {
                let cursor_canvas_y = hy + host_norm_y * hh;
                if cursor_canvas_y >= cy && cursor_canvas_y <= cy + ch {
                    let norm_y = ((cursor_canvas_y - cy) / ch.max(1.0)).clamp(0.0, 1.0) as f32;
                    return Some(EdgeTransition {
                        client_id: client.id.clone(),
                        edge: Edge::Right,
                        norm_x: 0.015,
                        norm_y,
                    });
                }
            }
        }

        // Client is to the LEFT of Host
        if hit_left && ((cx + cw) - hx).abs() <= SNAP_TOLERANCE {
            let dead_y = dead_px / bounds.height.max(1) as f64;
            if host_norm_y >= dead_y && host_norm_y <= (1.0 - dead_y) {
                let cursor_canvas_y = hy + host_norm_y * hh;
                if cursor_canvas_y >= cy && cursor_canvas_y <= cy + ch {
                    let norm_y = ((cursor_canvas_y - cy) / ch.max(1.0)).clamp(0.0, 1.0) as f32;
                    return Some(EdgeTransition {
                        client_id: client.id.clone(),
                        edge: Edge::Left,
                        norm_x: 0.985,
                        norm_y,
                    });
                }
            }
        }

        // Client is BELOW Host
        if hit_bottom && (cy - (hy + hh)).abs() <= SNAP_TOLERANCE {
            let dead_x = dead_px / bounds.width.max(1) as f64;
            if host_norm_x >= dead_x && host_norm_x <= (1.0 - dead_x) {
                let cursor_canvas_x = hx + host_norm_x * hw;
                if cursor_canvas_x >= cx && cursor_canvas_x <= cx + cw {
                    let norm_x = ((cursor_canvas_x - cx) / cw.max(1.0)).clamp(0.0, 1.0) as f32;
                    return Some(EdgeTransition {
                        client_id: client.id.clone(),
                        edge: Edge::Bottom,
                        norm_x,
                        norm_y: 0.015,
                    });
                }
            }
        }

        // Client is ABOVE Host
        if hit_top && ((cy + ch) - hy).abs() <= SNAP_TOLERANCE {
            let dead_x = dead_px / bounds.width.max(1) as f64;
            if host_norm_x >= dead_x && host_norm_x <= (1.0 - dead_x) {
                let cursor_canvas_x = hx + host_norm_x * hw;
                if cursor_canvas_x >= cx && cursor_canvas_x <= cx + cw {
                    let norm_x = ((cursor_canvas_x - cx) / cw.max(1.0)).clamp(0.0, 1.0) as f32;
                    return Some(EdgeTransition {
                        client_id: client.id.clone(),
                        edge: Edge::Top,
                        norm_x,
                        norm_y: 0.985,
                    });
                }
            }
        }
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn right_edge_respects_dead_corners() {
        let bounds = ScreenBounds {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let host = HostScreenLayout {
            x: 100.0,
            y: 100.0,
            width: 1920,
            height: 1080,
        };
        let hw = 1920.0 * CANVAS_SCALE;
        let client = WhitelistedClient {
            id: "c1".into(),
            name: "RightPC".into(),
            host_or_ip: "192.168.1.50".into(),
            x: 100.0 + hw,
            y: 100.0,
            width: 1920,
            height: 1080,
            dead_corner_px: None,
            enabled: true,
            mouse_sensitivity: 1.6,
            mouse_acceleration: 0.35,
            mouse_smoothing: 0.0,
            scroll_sensitivity: 1.0,
        };

        // Top-right dead corner (y=5 < 24px dead corner) -> must NOT switch
        let top_corner = check_host_edge_transition(
            1919,
            5,
            bounds,
            &host,
            &[client.clone()],
            &["c1".into()],
            24,
        );
        assert!(top_corner.is_none());

        // Middle of right edge -> MUST switch
        let mid = check_host_edge_transition(
            1919,
            540,
            bounds,
            &host,
            &[client],
            &["c1".into()],
            24,
        );
        let tr = mid.expect("expected right edge transition");
        assert_eq!(tr.client_id, "c1");
        assert_eq!(tr.edge, Edge::Right);
        assert!((tr.norm_y - 0.5).abs() < 0.02);
    }
}
