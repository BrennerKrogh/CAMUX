//! How panes divide the workspace: a tree in which each split shares its
//! area between two children.

use eframe::egui::{Rangef, Rect, pos2};
use serde::{Deserialize, Serialize};

pub type PaneId = u32;
pub type SplitId = u32;

/// Smallest share of a split either side may be resized to.
const MIN_RATIO: f32 = 0.1;

/// Where the second child of a split sits relative to the first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    /// Side by side; the second child is on the right.
    Right,
    /// Stacked; the second child is below.
    Down,
}

/// A direction to look for a neighbouring pane in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Toward {
    Left,
    Right,
    Up,
    Down,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Node {
    Pane(PaneId),
    Split {
        id: SplitId,
        direction: Direction,
        /// Share of the area given to `first`, 0.0..=1.0.
        ratio: f32,
        first: Box<Node>,
        second: Box<Node>,
    },
}

/// The line between the two children of a split.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Divider {
    pub split: SplitId,
    pub direction: Direction,
    pub rect: Rect,
    /// The whole area the split shares out; a drag is measured against it.
    pub area: Rect,
}

impl Node {
    /// Replaces pane `target` with a split holding `target` and `new`.
    /// Returns false if `target` is not in the tree.
    pub fn split(
        &mut self,
        target: PaneId,
        new: PaneId,
        split: SplitId,
        direction: Direction,
    ) -> bool {
        match self {
            Node::Pane(id) if *id == target => {
                *self = Node::Split {
                    id: split,
                    direction,
                    ratio: 0.5,
                    first: Box::new(Node::Pane(target)),
                    second: Box::new(Node::Pane(new)),
                };
                true
            }
            Node::Pane(_) => false,
            Node::Split { first, second, .. } => {
                first.split(target, new, split, direction)
                    || second.split(target, new, split, direction)
            }
        }
    }

    /// Replaces leaf `target` with a split holding `target` and `new`, with
    /// `new` first (left or above) if `before`, and each taking half.
    /// Returns false if `target` is not in the tree.
    pub fn insert_beside(
        &mut self,
        target: PaneId,
        new: PaneId,
        split: SplitId,
        direction: Direction,
        before: bool,
    ) -> bool {
        match self {
            Node::Pane(id) if *id == target => {
                let (first, second) = if before { (new, target) } else { (target, new) };
                *self = Node::Split {
                    id: split,
                    direction,
                    ratio: 0.5,
                    first: Box::new(Node::Pane(first)),
                    second: Box::new(Node::Pane(second)),
                };
                true
            }
            Node::Pane(_) => false,
            Node::Split { first, second, .. } => {
                first.insert_beside(target, new, split, direction, before)
                    || second.insert_beside(target, new, split, direction, before)
            }
        }
    }

    /// Puts leaf `new` where leaf `old` is. Returns false if `old` is not in
    /// the tree.
    pub fn replace(&mut self, old: PaneId, new: PaneId) -> bool {
        match self {
            Node::Pane(id) if *id == old => {
                *id = new;
                true
            }
            Node::Pane(_) => false,
            Node::Split { first, second, .. } => {
                first.replace(old, new) || second.replace(old, new)
            }
        }
    }

    /// The tree without pane `target`; its sibling takes over the space.
    /// `None` if `target` was the only pane.
    pub fn without(self, target: PaneId) -> Option<Node> {
        match self {
            Node::Pane(id) if id == target => None,
            Node::Pane(_) => Some(self),
            Node::Split {
                id,
                direction,
                ratio,
                first,
                second,
            } => match (first.without(target), second.without(target)) {
                (Some(first), Some(second)) => Some(Node::Split {
                    id,
                    direction,
                    ratio,
                    first: Box::new(first),
                    second: Box::new(second),
                }),
                (Some(remaining), None) | (None, Some(remaining)) => Some(remaining),
                (None, None) => None,
            },
        }
    }

    /// Turns the split that directly holds pane `target` from side by side
    /// to stacked, or back. Returns false if `target` has no split around it.
    pub fn rotate_around(&mut self, target: PaneId) -> bool {
        let Node::Split {
            direction,
            first,
            second,
            ..
        } = self
        else {
            return false;
        };
        let holds_target = [&**first, &**second]
            .into_iter()
            .any(|child| *child == Node::Pane(target));
        if holds_target {
            *direction = match direction {
                Direction::Right => Direction::Down,
                Direction::Down => Direction::Right,
            };
            return true;
        }
        first.rotate_around(target) || second.rotate_around(target)
    }

    /// The largest pane or split id in the tree.
    pub fn max_id(&self) -> u32 {
        match self {
            Node::Pane(id) => *id,
            Node::Split {
                id, first, second, ..
            } => (*id).max(first.max_id()).max(second.max_id()),
        }
    }

    /// Whether every split gives both children a usable share. A tree read
    /// from disk is checked with this before it is used.
    pub fn has_valid_ratios(&self) -> bool {
        match self {
            Node::Pane(_) => true,
            Node::Split {
                ratio,
                first,
                second,
                ..
            } => {
                (MIN_RATIO..=1.0 - MIN_RATIO).contains(ratio)
                    && first.has_valid_ratios()
                    && second.has_valid_ratios()
            }
        }
    }

    /// Panes in reading order: first child before second.
    pub fn panes(&self) -> Vec<PaneId> {
        match self {
            Node::Pane(id) => vec![*id],
            Node::Split { first, second, .. } => {
                let mut panes = first.panes();
                panes.extend(second.panes());
                panes
            }
        }
    }

    /// Sets the share of split `target` given to its first child.
    pub fn set_ratio(&mut self, target: SplitId, new_ratio: f32) {
        if let Node::Split {
            id,
            ratio,
            first,
            second,
            ..
        } = self
        {
            if *id == target {
                *ratio = new_ratio.clamp(MIN_RATIO, 1.0 - MIN_RATIO);
            } else {
                first.set_ratio(target, new_ratio);
                second.set_ratio(target, new_ratio);
            }
        }
    }

    /// Lays the tree out in `area`, leaving `gap` between the children of
    /// each split for its divider.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn arrange(&self, area: Rect, gap: f32) -> (Vec<(PaneId, Rect)>, Vec<Divider>) {
        self.arrange_shown(area, gap, &|_| true)
    }

    /// As [`Self::arrange`], leaving out the leaves `shown` rejects. Whatever
    /// sits beside a leaf that is left out takes its space, and the leaf
    /// keeps its place in the tree for when it shows again.
    pub fn arrange_shown(
        &self,
        area: Rect,
        gap: f32,
        shown: &dyn Fn(PaneId) -> bool,
    ) -> (Vec<(PaneId, Rect)>, Vec<Divider>) {
        let mut panes = Vec::new();
        let mut dividers = Vec::new();
        self.arrange_into(area, gap, shown, &mut panes, &mut dividers);
        (panes, dividers)
    }

    /// Whether any leaf under this node is showing.
    fn shows(&self, shown: &dyn Fn(PaneId) -> bool) -> bool {
        match self {
            Node::Pane(id) => shown(*id),
            Node::Split { first, second, .. } => first.shows(shown) || second.shows(shown),
        }
    }

    fn arrange_into(
        &self,
        area: Rect,
        gap: f32,
        shown: &dyn Fn(PaneId) -> bool,
        panes: &mut Vec<(PaneId, Rect)>,
        dividers: &mut Vec<Divider>,
    ) {
        match self {
            Node::Pane(id) => {
                if shown(*id) {
                    panes.push((*id, area));
                }
            }
            Node::Split { first, second, .. }
                if !(first.shows(shown) && second.shows(shown)) =>
            {
                // One side has nothing to show: the other takes it all.
                first.arrange_into(area, gap, shown, panes, dividers);
                second.arrange_into(area, gap, shown, panes, dividers);
            }
            Node::Split {
                id,
                direction,
                ratio,
                first,
                second,
            } => {
                let (first_area, divider, second_area) = match direction {
                    Direction::Right => {
                        let x = (area.left() + (area.width() - gap) * ratio).round();
                        (
                            Rect::from_min_max(area.min, pos2(x, area.bottom())),
                            Rect::from_min_max(pos2(x, area.top()), pos2(x + gap, area.bottom())),
                            Rect::from_min_max(pos2(x + gap, area.top()), area.max),
                        )
                    }
                    Direction::Down => {
                        let y = (area.top() + (area.height() - gap) * ratio).round();
                        (
                            Rect::from_min_max(area.min, pos2(area.right(), y)),
                            Rect::from_min_max(pos2(area.left(), y), pos2(area.right(), y + gap)),
                            Rect::from_min_max(pos2(area.left(), y + gap), area.max),
                        )
                    }
                };
                dividers.push(Divider {
                    split: *id,
                    direction: *direction,
                    rect: divider,
                    area,
                });
                first.arrange_into(first_area, gap, shown, panes, dividers);
                second.arrange_into(second_area, gap, shown, panes, dividers);
            }
        }
    }
}

/// The pane next to `from` in the given direction, judged by where panes
/// were last drawn: the nearest one that lies on that side and overlaps
/// `from` along the other axis.
pub fn neighbor(panes: &[(PaneId, Rect)], from: PaneId, toward: Toward) -> Option<PaneId> {
    let &(_, origin) = panes.iter().find(|(id, _)| *id == from)?;
    panes
        .iter()
        .filter(|(id, _)| *id != from)
        .filter_map(|&(id, rect)| {
            let (distance, overlap) = match toward {
                Toward::Left => (
                    origin.left() - rect.right(),
                    overlap(origin.y_range(), rect.y_range()),
                ),
                Toward::Right => (
                    rect.left() - origin.right(),
                    overlap(origin.y_range(), rect.y_range()),
                ),
                Toward::Up => (
                    origin.top() - rect.bottom(),
                    overlap(origin.x_range(), rect.x_range()),
                ),
                Toward::Down => (
                    rect.top() - origin.bottom(),
                    overlap(origin.x_range(), rect.x_range()),
                ),
            };
            (distance >= 0.0 && overlap > 0.0).then_some((id, distance, overlap))
        })
        // Nearest first; among equally near panes, the one sharing the most edge.
        .min_by(|a, b| a.1.total_cmp(&b.1).then(b.2.total_cmp(&a.2)))
        .map(|(id, _, _)| id)
}

/// Length shared by two ranges.
fn overlap(a: Rangef, b: Rangef) -> f32 {
    a.max.min(b.max) - a.min.max(b.min)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area() -> Rect {
        Rect::from_min_max(pos2(0.0, 0.0), pos2(801.0, 601.0))
    }

    /// Pane 1 on the left; panes 2 (top) and 3 (bottom) on the right.
    fn three_panes() -> Node {
        let mut tree = Node::Pane(1);
        assert!(tree.split(1, 2, 10, Direction::Right));
        assert!(tree.split(2, 3, 11, Direction::Down));
        tree
    }

    #[test]
    fn splitting_halves_the_target_pane() {
        let mut tree = Node::Pane(1);
        assert!(tree.split(1, 2, 10, Direction::Right));
        let (panes, dividers) = tree.arrange(area(), 1.0);
        assert_eq!(
            panes,
            [
                (1, Rect::from_min_max(pos2(0.0, 0.0), pos2(400.0, 601.0))),
                (2, Rect::from_min_max(pos2(401.0, 0.0), pos2(801.0, 601.0))),
            ]
        );
        assert_eq!(dividers.len(), 1);
        assert_eq!(dividers[0].rect.width(), 1.0);
    }

    #[test]
    fn splitting_down_stacks_the_new_pane_below() {
        let mut tree = Node::Pane(1);
        assert!(tree.split(1, 2, 10, Direction::Down));
        let (panes, _) = tree.arrange(area(), 1.0);
        assert_eq!(panes[0].1.bottom(), 300.0);
        assert_eq!(panes[1].1.top(), 301.0);
        assert_eq!(panes[1].1.width(), 801.0);
    }

    #[test]
    fn splitting_an_unknown_pane_changes_nothing() {
        let mut tree = Node::Pane(1);
        assert!(!tree.split(9, 2, 10, Direction::Right));
        assert_eq!(tree, Node::Pane(1));
    }

    #[test]
    fn rotating_turns_only_the_split_around_the_pane() {
        let mut tree = three_panes();
        // Pane 3 shares a stacked split with pane 2; make it side by side.
        assert!(tree.rotate_around(3));
        let (panes, _) = tree.arrange(area(), 1.0);
        assert_eq!(panes[1].1.top(), panes[2].1.top());
        assert!(panes[2].1.left() > panes[1].1.left());
        // The outer split, holding pane 1, is untouched.
        assert_eq!(panes[0].1.height(), 601.0);

        assert!(tree.rotate_around(3));
        assert_eq!(tree, three_panes());
    }

    #[test]
    fn rotating_a_lone_pane_does_nothing() {
        let mut tree = Node::Pane(1);
        assert!(!tree.rotate_around(1));
        assert_eq!(tree, Node::Pane(1));
    }

    #[test]
    fn ids_and_ratios_are_checked() {
        let mut tree = three_panes();
        assert_eq!(tree.max_id(), 11);
        assert!(tree.has_valid_ratios());
        if let Node::Split { ratio, .. } = &mut tree {
            *ratio = 1.5;
        }
        assert!(!tree.has_valid_ratios());
    }

    #[test]
    fn panes_are_listed_in_reading_order() {
        assert_eq!(three_panes().panes(), [1, 2, 3]);
    }

    #[test]
    fn removing_a_pane_gives_its_space_to_the_sibling() {
        let tree = three_panes().without(2).expect("panes remain");
        assert_eq!(tree.panes(), [1, 3]);
        let (panes, dividers) = tree.arrange(area(), 1.0);
        assert_eq!(dividers.len(), 1);
        // Pane 3 now fills the whole right half.
        assert_eq!(panes[1].1.height(), 601.0);
    }

    #[test]
    fn removing_the_last_pane_leaves_nothing() {
        assert_eq!(Node::Pane(1).without(1), None);
    }

    #[test]
    fn ratio_is_kept_within_bounds() {
        let mut tree = three_panes();
        tree.set_ratio(10, 0.99);
        let (panes, _) = tree.arrange(area(), 1.0);
        assert_eq!(panes[0].1.width(), 720.0);
        tree.set_ratio(10, 0.25);
        let (panes, _) = tree.arrange(area(), 1.0);
        assert_eq!(panes[0].1.width(), 200.0);
    }

    #[test]
    fn neighbors_follow_the_layout() {
        let (panes, _) = three_panes().arrange(area(), 1.0);
        assert_eq!(neighbor(&panes, 1, Toward::Right), Some(2));
        assert_eq!(neighbor(&panes, 2, Toward::Down), Some(3));
        assert_eq!(neighbor(&panes, 3, Toward::Up), Some(2));
        assert_eq!(neighbor(&panes, 3, Toward::Left), Some(1));
        assert_eq!(neighbor(&panes, 2, Toward::Left), Some(1));
        assert_eq!(neighbor(&panes, 1, Toward::Left), None);
        assert_eq!(neighbor(&panes, 2, Toward::Up), None);
    }
}
