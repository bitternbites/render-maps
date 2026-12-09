//! Deterministic collision-avoiding placement for map labels and landmarks.
//!
//! [`TextMeasurer`] measures glyph bounds directly from the locked font bytes,
//! and [`CollisionPlacer`] greedily places landmarks and labels within safe
//! canvas margins while reserving space around the center pin marker. Dropped
//! candidates and their [`DropReason`] are recorded in [`LayoutReport`].

use crate::error::RenderError;
use crate::map::classify::{LabelCandidate, LandmarkIcon};
use crate::style::{
    CANVAS_PX, LABEL_FONT_PX, LANDMARK_BADGE_R, LANDMARK_FONT_PX, LANDMARK_LABEL_GAP,
    MARKER_HALO_R, MAX_LABELS, MAX_LANDMARKS, SAFE_EDGE_PX, TEXT_HALO_PAD,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextAnchor {
    Start,
    Middle,
    End,
}

impl TextAnchor {
    pub fn as_svg_attr(self) -> &'static str {
        match self {
            TextAnchor::Start => "start",
            TextAnchor::Middle => "middle",
            TextAnchor::End => "end",
        }
    }
}

#[derive(Debug, Clone)]
pub struct PlacedLabel {
    pub name: String,
    pub x: f64,
    pub y: f64,
    pub text_anchor: TextAnchor,
}

#[derive(Debug, Clone)]
pub struct PlacedLandmark {
    pub name: String,
    pub badge_x: f64,
    pub badge_y: f64,
    pub text_x: f64,
    pub text_y: f64,
    pub text_anchor: TextAnchor,
    pub icon: LandmarkIcon,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropReason {
    Collision,
    OutOfBounds,
    BudgetExceeded,
}

impl DropReason {
    pub fn as_str(self) -> &'static str {
        match self {
            DropReason::Collision => "collision",
            DropReason::OutOfBounds => "out_of_bounds",
            DropReason::BudgetExceeded => "budget_exceeded",
        }
    }
}

#[derive(Debug, Clone)]
pub struct DroppedItem {
    pub kind: &'static str,
    pub name: String,
    pub reason: DropReason,
}

#[derive(Debug, Clone, Default)]
pub struct LayoutReport {
    pub dropped: Vec<DroppedItem>,
}

#[derive(Debug, Clone, Default)]
pub struct LayoutResult {
    pub labels: Vec<PlacedLabel>,
    pub landmarks: Vec<PlacedLandmark>,
    pub report: LayoutReport,
}

#[derive(Debug, Clone, Copy)]
struct Rect {
    min_x: f64,
    min_y: f64,
    max_x: f64,
    max_y: f64,
}

impl Rect {
    fn intersects(&self, other: &Rect) -> bool {
        self.min_x < other.max_x
            && self.max_x > other.min_x
            && self.min_y < other.max_y
            && self.max_y > other.min_y
    }

    fn within_safe_bounds(&self) -> bool {
        let max = (CANVAS_PX as f64) - SAFE_EDGE_PX;
        self.min_x >= SAFE_EDGE_PX
            && self.min_y >= SAFE_EDGE_PX
            && self.max_x <= max
            && self.max_y <= max
    }
}

pub struct TextMeasurer<'a> {
    face: rustybuzz::Face<'a>,
    upem: f64,
}

impl<'a> TextMeasurer<'a> {
    pub fn new(font_bytes: &'a [u8]) -> Result<Self, RenderError> {
        let face = rustybuzz::Face::from_slice(font_bytes, 0).ok_or_else(|| {
            RenderError::FontIntegrity {
                target: "in-memory font".to_string(),
                message: "rustybuzz failed to parse font face".to_string(),
            }
        })?;
        let upem = (face.units_per_em() as f64).max(1.0);
        Ok(Self { face, upem })
    }

    /// Measure shaped single-line `(width_px, height_px)` for `text` at `font_px`.
    pub fn measure(&self, text: &str, font_px: f64) -> (f64, f64) {
        if text.is_empty() {
            return (0.0, font_px);
        }
        let mut buf = rustybuzz::UnicodeBuffer::new();
        buf.push_str(text);
        let glyph_buf = rustybuzz::shape(&self.face, &[], buf);
        let adv: i64 = glyph_buf
            .glyph_positions()
            .iter()
            .map(|p| p.x_advance as i64)
            .sum();
        let width_px = (adv as f64) * font_px / self.upem;
        let metric_h =
            ((self.face.ascender() - self.face.descender()) as f64) * font_px / self.upem;
        let height_px = metric_h.max(font_px);
        (width_px, height_px)
    }
}

fn text_bbox(x: f64, y: f64, tw: f64, th: f64, anchor: TextAnchor) -> Rect {
    let (left, right) = match anchor {
        TextAnchor::Start => (x, x + tw),
        TextAnchor::Middle => (x - tw * 0.5, x + tw * 0.5),
        TextAnchor::End => (x - tw, x),
    };
    let top = y - th * 0.5;
    let bottom = y + th * 0.5;
    Rect {
        min_x: left - TEXT_HALO_PAD,
        min_y: top - TEXT_HALO_PAD,
        max_x: right + TEXT_HALO_PAD,
        max_y: bottom + TEXT_HALO_PAD,
    }
}

pub struct CollisionPlacer {
    primary_center: (f64, f64),
    primary_r: f64,
    occupied: Vec<Rect>,
}

impl CollisionPlacer {
    /// Initialize placer with the primary target marker `(600, 600, r = 34 + 6 = 40)` reserved.
    pub fn new() -> Self {
        let cx = (CANVAS_PX as f64) / 2.0;
        let cy = (CANVAS_PX as f64) / 2.0;
        let r = MARKER_HALO_R + 6.0;
        let primary = Rect {
            min_x: cx - r,
            min_y: cy - r,
            max_x: cx + r,
            max_y: cy + r,
        };
        Self {
            primary_center: (cx, cy),
            primary_r: r,
            occupied: vec![primary],
        }
    }

    fn collides(&self, rect: &Rect) -> bool {
        self.occupied.iter().any(|o| o.intersects(rect))
    }

    /// Circular collision check against the primary marker plus AABB check against other items,
    /// avoiding false diagonal corner collisions for circular landmark badges near the center.
    fn badge_collides(&self, cx: f64, cy: f64, r: f64, badge_rect: &Rect) -> bool {
        if (cx - self.primary_center.0).hypot(cy - self.primary_center.1) < self.primary_r + r {
            return true;
        }
        self.occupied
            .iter()
            .skip(1)
            .any(|o| o.intersects(badge_rect))
    }

    /// Deterministically place `#labels` (up to `MAX_LABELS`) followed by `#landmarks` (up to `MAX_LANDMARKS`).
    pub fn place_all(
        mut self,
        label_candidates: &[LabelCandidate],
        landmark_candidates: &[LabelCandidate],
        measurer: &TextMeasurer<'_>,
    ) -> LayoutResult {
        let mut res = LayoutResult::default();

        // 1. Place geographic #labels (42 px)
        for cand in label_candidates {
            if res.labels.len() >= MAX_LABELS {
                res.report.dropped.push(DroppedItem {
                    kind: "label",
                    name: cand.name.clone(),
                    reason: DropReason::BudgetExceeded,
                });
                continue;
            }
            let (tw, th) = measurer.measure(&cand.name, LABEL_FONT_PX);
            let offsets = [(0.0, 0.0), (0.0, -(th * 0.75)), (0.0, th * 0.75)];

            let mut placed = false;
            let mut saw_in_bounds = false;
            for (dx, dy) in offsets {
                let tx = cand.x + dx;
                let ty = cand.y + dy;
                let rect = text_bbox(tx, ty, tw, th, TextAnchor::Middle);
                if !rect.within_safe_bounds() {
                    continue;
                }
                saw_in_bounds = true;
                if !self.collides(&rect) {
                    self.occupied.push(rect);
                    res.labels.push(PlacedLabel {
                        name: cand.name.clone(),
                        x: tx,
                        y: ty,
                        text_anchor: TextAnchor::Middle,
                    });
                    placed = true;
                    break;
                }
            }
            if !placed {
                res.report.dropped.push(DroppedItem {
                    kind: "label",
                    name: cand.name.clone(),
                    reason: if saw_in_bounds {
                        DropReason::Collision
                    } else {
                        DropReason::OutOfBounds
                    },
                });
            }
        }

        // 2. Place #landmarks (40 px + r=26 badge)
        for cand in landmark_candidates {
            if res.landmarks.len() >= MAX_LANDMARKS {
                res.report.dropped.push(DroppedItem {
                    kind: "landmark",
                    name: cand.name.clone(),
                    reason: DropReason::BudgetExceeded,
                });
                continue;
            }

            let badge_pad = LANDMARK_BADGE_R + 2.0;
            let badge_rect = Rect {
                min_x: cand.x - badge_pad,
                min_y: cand.y - badge_pad,
                max_x: cand.x + badge_pad,
                max_y: cand.y + badge_pad,
            };
            if !badge_rect.within_safe_bounds() {
                res.report.dropped.push(DroppedItem {
                    kind: "landmark",
                    name: cand.name.clone(),
                    reason: DropReason::OutOfBounds,
                });
                continue;
            }
            if self.badge_collides(cand.x, cand.y, badge_pad, &badge_rect) {
                res.report.dropped.push(DroppedItem {
                    kind: "landmark",
                    name: cand.name.clone(),
                    reason: DropReason::Collision,
                });
                continue;
            }

            let (tw, th) = measurer.measure(&cand.name, LANDMARK_FONT_PX);
            let r = LANDMARK_BADGE_R;
            let gap = LANDMARK_LABEL_GAP;
            let candidates = [
                (0.0, r + gap + th * 0.5, TextAnchor::Middle), // below
                (0.0, -(r + gap + th * 0.5), TextAnchor::Middle), // above
                (r + gap, 0.0, TextAnchor::Start),             // right
                (-(r + gap), 0.0, TextAnchor::End),            // left
            ];

            let mut placed = false;
            let mut saw_in_bounds = false;
            for (dx, dy, anchor) in candidates {
                let tx = cand.x + dx;
                let ty = cand.y + dy;
                let t_rect = text_bbox(tx, ty, tw, th, anchor);
                if !t_rect.within_safe_bounds() {
                    continue;
                }
                saw_in_bounds = true;
                if !self.collides(&t_rect) {
                    self.occupied.push(badge_rect);
                    self.occupied.push(t_rect);
                    res.landmarks.push(PlacedLandmark {
                        name: cand.name.clone(),
                        badge_x: cand.x,
                        badge_y: cand.y,
                        text_x: tx,
                        text_y: ty,
                        text_anchor: anchor,
                        icon: cand.icon,
                    });
                    placed = true;
                    break;
                }
            }
            if !placed {
                res.report.dropped.push(DroppedItem {
                    kind: "landmark",
                    name: cand.name.clone(),
                    reason: if saw_in_bounds {
                        DropReason::Collision
                    } else {
                        DropReason::OutOfBounds
                    },
                });
            }
        }

        res
    }
}

impl Default for CollisionPlacer {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn subset_font() -> Vec<u8> {
        std::fs::read("tests/fixtures/fonts/test-cjk-subset.otf")
            .expect("subset font fixture must exist")
    }

    #[test]
    fn measures_cjk_and_ascii_widths_with_rustybuzz() {
        let font = subset_font();
        let measurer = TextMeasurer::new(&font).unwrap();
        let (w_cjk, h_cjk) = measurer.measure("淡水河", 42.0);
        let (w_ascii, _) = measurer.measure("ABC", 42.0);
        assert!(
            w_cjk > 100.0 && w_cjk < 160.0,
            "unexpected CJK width: {w_cjk}"
        );
        assert!(h_cjk >= 42.0);
        assert!(w_ascii > 50.0 && w_ascii < w_cjk);
    }

    #[test]
    fn enforces_budgets_primary_marker_reservation_and_drop_reasons() {
        let font = subset_font();
        let measurer = TextMeasurer::new(&font).unwrap();

        let landmarks: Vec<LabelCandidate> = vec![
            // Collides directly with primary marker (600, 600)
            LabelCandidate {
                name: "中心衝突點".into(),
                norm_key: "中心衝突點".into(),
                x: 600.0,
                y: 600.0,
                priority: 1,
                upstream_rank: 1,
                dist_to_center_px: 0.0,
                icon: LandmarkIcon::Place,
            },
            // Out of safe bounds
            LabelCandidate {
                name: "邊界點".into(),
                norm_key: "邊界點".into(),
                x: 10.0,
                y: 10.0,
                priority: 1,
                upstream_rank: 2,
                dist_to_center_px: 800.0,
                icon: LandmarkIcon::Place,
            },
            // 7 well-spaced valid landmarks (only MAX_LANDMARKS allowed)
            LabelCandidate {
                name: "挖子尾".into(),
                norm_key: "1".into(),
                x: 220.0,
                y: 200.0,
                priority: 2,
                upstream_rank: 1,
                dist_to_center_px: 100.0,
                icon: LandmarkIcon::Park,
            },
            LabelCandidate {
                name: "八里左岸".into(),
                norm_key: "2".into(),
                x: 500.0,
                y: 200.0,
                priority: 2,
                upstream_rank: 2,
                dist_to_center_px: 110.0,
                icon: LandmarkIcon::Park,
            },
            LabelCandidate {
                name: "淡水河".into(),
                norm_key: "3".into(),
                x: 850.0,
                y: 200.0,
                priority: 2,
                upstream_rank: 3,
                dist_to_center_px: 120.0,
                icon: LandmarkIcon::Park,
            },
            LabelCandidate {
                name: "十三行博物館".into(),
                norm_key: "4".into(),
                x: 220.0,
                y: 900.0,
                priority: 2,
                upstream_rank: 4,
                dist_to_center_px: 130.0,
                icon: LandmarkIcon::Shopping,
            },
            LabelCandidate {
                name: "觀音山風景區".into(),
                norm_key: "5".into(),
                x: 550.0,
                y: 900.0,
                priority: 2,
                upstream_rank: 5,
                dist_to_center_px: 140.0,
                icon: LandmarkIcon::Park,
            },
            LabelCandidate {
                name: "測試地標".into(),
                norm_key: "6".into(),
                x: 920.0,
                y: 900.0,
                priority: 2,
                upstream_rank: 6,
                dist_to_center_px: 150.0,
                icon: LandmarkIcon::Museum,
            },
            LabelCandidate {
                name: "台灣海峽".into(),
                norm_key: "7".into(),
                x: 920.0,
                y: 500.0,
                priority: 2,
                upstream_rank: 7,
                dist_to_center_px: 160.0,
                icon: LandmarkIcon::Place,
            },
        ];

        let res = CollisionPlacer::new().place_all(&[], &landmarks, &measurer);
        assert_eq!(res.landmarks.len(), MAX_LANDMARKS);
        assert!(res
            .report
            .dropped
            .iter()
            .any(|d| d.name == "中心衝突點" && d.reason == DropReason::Collision));
        assert!(res
            .report
            .dropped
            .iter()
            .any(|d| d.name == "邊界點" && d.reason == DropReason::OutOfBounds));
        assert!(res
            .report
            .dropped
            .iter()
            .any(|d| d.name == "台灣海峽" && d.reason == DropReason::BudgetExceeded));
    }
}
