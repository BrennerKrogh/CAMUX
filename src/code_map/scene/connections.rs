use std::collections::HashSet;
use std::ops::Range;

use eframe::egui::{self, Color32, FontId, Pos2, Rect, Shape, Stroke, Vec2, vec2};

use super::{BoxShape, EnclosureLabel, Face, Focus, Palette, Selection, cross, segment_distance};
use crate::code_map::external;
use crate::code_map::links::Note;
use crate::code_map::project::{Edge, Project, View};

#[derive(Clone, Copy)]
struct Vertex {
    pos: Pos2,
    depth: f32,
}

pub(super) struct Connection {
    id: usize,
    curve: [Pos2; 3],
    strokes: Vec<Vec<Pos2>>,
}

/// The icon that marks a connection and is clicked to select it.
pub(super) struct Badge {
    pub id: usize,
    pub rect: Rect,
}

const BADGE: Vec2 = vec2(20.0, 13.0);
/// Widest a connection's description is drawn under its icon.
const NOTE_WIDTH: f32 = 230.0;

pub(super) fn build(
    view: &View,
    boxes: &[BoxShape],
    overview: bool,
    selected: Option<Selection>,
    focus: Option<&Focus>,
) -> Vec<Connection> {
    let visible_edges: Vec<_> = view
        .edges
        .iter()
        .enumerate()
        .filter(|&(id, edge)| {
            if selected == Some(Selection::Edge(id))
                || focus.is_some_and(|focus| focus.file && focus.edges[id])
            {
                return true;
            }
            if id >= view.external_edge_start {
                return true;
            }
            if view.is_bundle(id) {
                return overview;
            }
            let from = view.nodes[edge.from].parent;
            let to = view.nodes[edge.to].parent;
            !(overview && from.is_some() && to.is_some() && from != to)
        })
        .collect();
    let directions: HashSet<_> = visible_edges
        .iter()
        .map(|(_, edge)| (edge.from, edge.to))
        .collect();

    visible_edges
        .into_iter()
        .filter_map(|(id, edge)| {
            let from = &boxes[edge.from];
            let to = &boxes[edge.to];
            let reverse = directions.contains(&(edge.to, edge.from));
            Connection::new(id, from, to, reverse, boxes)
        })
        .collect()
}

impl Connection {
    fn new(
        id: usize,
        from: &BoxShape,
        to: &BoxShape,
        reverse: bool,
        boxes: &[BoxShape],
    ) -> Option<Self> {
        let delta = to.center - from.center;
        let normal = vec2(-delta.y, delta.x).normalized();
        let anchor = from.center + delta * 0.5 + normal * if reverse { 30.0 } else { 13.0 };
        let (mut start, mut za) = from.port(anchor);
        let (mut end, mut zb) = to.port(anchor);
        if from.enclosure && to.enclosure && (end - start).dot(delta) <= 0.0 {
            // The enclosures are transparent, so an overlapping projection can
            // use their centers. The solid cards still occlude this route.
            (start, za) = (from.center, from.perspective);
            (end, zb) = (to.center, to.perspective);
        }
        if start.distance(end) < 8.0 {
            return None;
        }

        let control = anchor + normal * if reverse { 20.0 } else { 8.0 };
        let curve = [start, control, end];
        let path: Vec<_> = (0..=16)
            .map(|i| {
                let t = i as f32 / 16.0;
                Vertex {
                    pos: curve_at(curve, t),
                    depth: za + (zb - za) * t,
                }
            })
            .collect();
        let direction = (end - control).normalized();
        let side = vec2(-direction.y, direction.x);
        let base_depth = zb + (za - zb) * (8.0 / end.distance(start)).min(1.0);
        let head = [
            Vertex {
                pos: end - direction * 8.0 + side * 3.3,
                depth: base_depth,
            },
            Vertex {
                pos: end,
                depth: zb,
            },
            Vertex {
                pos: end - direction * 8.0 - side * 3.3,
                depth: base_depth,
            },
        ];
        let bounds =
            Rect::from_points(&curve).union(Rect::from_points(&head.map(|vertex| vertex.pos)));
        let blockers: Vec<_> = boxes
            .iter()
            .filter(|shape| !shape.enclosure && shape.bounds.intersects(bounds))
            .collect();
        let mut strokes = Vec::new();
        visible_strokes(&path, &blockers, &mut strokes);
        visible_strokes(&head, &blockers, &mut strokes);
        (!strokes.is_empty()).then_some(Self { id, curve, strokes })
    }

    fn distance(&self, pos: Pos2) -> f32 {
        self.strokes
            .iter()
            .flat_map(|stroke| stroke.windows(2))
            .map(|segment| segment_distance(pos, segment[0], segment[1]))
            .fold(f32::INFINITY, f32::min)
    }
}

fn curve_at([start, control, end]: [Pos2; 3], t: f32) -> Pos2 {
    start.lerp(control, t).lerp(control.lerp(end, t), t)
}

fn visible_strokes(path: &[Vertex], blockers: &[&BoxShape], strokes: &mut Vec<Vec<Pos2>>) {
    let mut stroke = Vec::new();
    let mut hidden = Vec::new();
    for segment in path.windows(2) {
        let (a, b) = (segment[0], segment[1]);
        let bounds = Rect::from_two_pos(a.pos, b.pos);
        hidden.clear();
        for shape in blockers
            .iter()
            .filter(|shape| shape.bounds.intersects(bounds))
        {
            hidden.extend(
                shape
                    .faces
                    .iter()
                    .filter(|face| face.visible())
                    .filter_map(|face| occluded_interval(face, a, b)),
            );
        }
        hidden.sort_unstable_by(|x, y| x.start.total_cmp(&y.start));

        let mut visible_from = 0.0_f32;
        for interval in &hidden {
            if visible_from < interval.start {
                if stroke.is_empty() {
                    stroke.push(a.pos.lerp(b.pos, visible_from));
                }
                stroke.push(a.pos.lerp(b.pos, interval.start));
            }
            if !stroke.is_empty() {
                strokes.push(std::mem::take(&mut stroke));
            }
            visible_from = visible_from.max(interval.end);
        }
        if visible_from < 1.0 {
            if stroke.is_empty() {
                stroke.push(a.pos.lerp(b.pos, visible_from));
            }
            stroke.push(b.pos);
        }
    }
    if !stroke.is_empty() {
        strokes.push(stroke);
    }
}

fn occluded_interval(face: &Face, a: Vertex, b: Vertex) -> Option<Range<f32>> {
    let mut interval = 0.0..1.0;
    // Clip to the clockwise face's screen footprint, then to the part of the
    // segment farther from the eye than that face. All five tests are linear.
    for (i, &start) in face.polygon.iter().enumerate() {
        let side = face.polygon[(i + 1) % 4] - start;
        clip(
            &mut interval,
            cross(side, a.pos - start),
            cross(side, b.pos - start),
        )?;
    }
    let behind = |vertex: Vertex| vertex.depth - face.depth_at(vertex.pos) + 0.00005;
    clip(&mut interval, behind(a), behind(b))?;
    Some(interval)
}

fn clip(interval: &mut Range<f32>, a: f32, b: f32) -> Option<()> {
    if a > 0.0 && b > 0.0 {
        return None;
    }
    if a > 0.0 {
        interval.start = interval.start.max(a / (a - b));
    } else if b > 0.0 {
        interval.end = interval.end.min(a / (a - b));
    }
    (interval.start < interval.end).then_some(())
}

pub(super) fn badges(
    painter: &egui::Painter,
    view: &View,
    connections: &[Connection],
    boxes: &[BoxShape],
    headers: &[EnclosureLabel],
) -> Vec<Badge> {
    let mut badges: Vec<Badge> = Vec::new();
    for connection in connections
        .iter()
        .filter(|connection| view.is_bundle(connection.id))
    {
        for t in [0.5, 0.4, 0.6, 0.3, 0.7] {
            let pos = curve_at(connection.curve, t);
            let rect = Rect::from_center_size(pos, BADGE);
            if painter.clip_rect().contains_rect(rect)
                && connection.distance(pos) < 1.0
                && !boxes
                    .iter()
                    .any(|shape| !shape.enclosure && shape.bounds.intersects(rect))
                && !headers.iter().any(|header| header.rect.intersects(rect))
                && !badges.iter().any(|other| other.rect.intersects(rect))
            {
                badges.push(Badge {
                    id: connection.id,
                    rect,
                });
                break;
            }
        }
    }
    badges
}

pub(super) fn pick(connections: &[Connection], pos: Pos2, radius: f32) -> Option<usize> {
    connections
        .iter()
        .map(|connection| (connection.distance(pos), connection.id))
        .filter(|&(distance, _)| distance <= radius)
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, id)| id)
}

/// A connection's line width: thicker the more important the model rated
/// it, from 1 (incidental, such as the theme) to 4 (critical, such as a
/// password store). Unrated connections keep the plain width.
fn line_width(importance: Option<u8>, bundled: bool) -> f32 {
    let width = match importance {
        Some(1) => 0.7,
        Some(2) => 1.3,
        Some(3) => 2.2,
        Some(_) => 3.4,
        None => 1.0,
    };
    if bundled { width + 0.4 } else { width }
}

pub(super) fn draw(
    (painter, dimmed): (&egui::Painter, &egui::Painter),
    view: &View,
    mut connections: Vec<Connection>,
    mut badges: Vec<Badge>,
    notes: &[Note],
    palette: Palette,
    (selected, hovered): (Option<Selection>, Option<Selection>),
    focus: Option<&Focus>,
) {
    let active = |id| [selected, hovered].contains(&Some(Selection::Edge(id)));
    let in_focus = |id| focus.is_none_or(|focus| focus.edges[id]);
    let edge_painter = |id| if in_focus(id) { painter } else { dimmed };
    // A selected connection always gets an icon, to hang its description on.
    if let Some(Selection::Edge(id)) = selected
        && !badges.iter().any(|badge| badge.id == id)
        && let Some(connection) = connections.iter().find(|connection| connection.id == id)
    {
        badges.push(Badge {
            id,
            rect: Rect::from_center_size(curve_at(connection.curve, 0.5), BADGE),
        });
    }
    connections.sort_by_key(|connection| (in_focus(connection.id), active(connection.id)));
    let context = hovered.or(selected);
    for connection in connections {
        let id = connection.id;
        let bundled = view.is_bundle(id);
        let service = view
            .service(view.edges[id].to)
            .map(|service| external::color(service.kind, palette));
        let related = |node| incident(view, &view.edges[id], node);
        let importance = match notes.get(id) {
            Some(Note::Ready(_, importance)) => *importance,
            _ => None,
        };
        let base = line_width(importance, bundled);
        let (width, color) = if active(id) {
            (
                (base + 1.0).max(2.4),
                service
                    .unwrap_or(palette.accent)
                    .lerp_to_gamma(palette.text, 0.25),
            )
        } else {
            let tone = match context {
                _ if focus.is_some() && in_focus(id) => 0.65,
                _ if focus.is_some() => 0.28,
                Some(Selection::Node(node)) if related(node) => 0.65,
                Some(_) => 0.22,
                None if bundled => 0.54,
                None => 0.35,
            };
            (
                base,
                palette.plane.lerp_to_gamma(
                    service.unwrap_or(palette.text),
                    if service.is_some() {
                        (tone + 0.25_f32).min(1.0)
                    } else {
                        tone
                    },
                ),
            )
        };
        let stroke = Stroke::new(width, color);
        edge_painter(id).extend(
            connection
                .strokes
                .into_iter()
                .map(|points| Shape::line(points, stroke)),
        );
    }
    for badge in badges {
        let painter = edge_painter(badge.id);
        let border = if active(badge.id) {
            palette.accent
        } else {
            palette.grid
        };
        painter.rect(
            badge.rect,
            3.0,
            palette.surface,
            Stroke::new(1.0, border),
            egui::StrokeKind::Inside,
        );
        // Filled once the connection has a description, hollow until then.
        match notes.get(badge.id) {
            Some(Note::Ready(..)) => link_icon(painter, badge.rect, palette.accent, None),
            _ => link_icon(
                painter,
                badge.rect,
                palette.text_secondary,
                Some(palette.surface),
            ),
        }
        if selected == Some(Selection::Edge(badge.id)) {
            let foundation = view.service(view.edges[badge.id].to).is_some();
            note(
                painter,
                badge.rect,
                notes.get(badge.id),
                palette,
                foundation,
            );
        }
    }
}

/// Two joined dots: one thing linked to another. `hollow` gives the colour
/// inside the dots when they are drawn as rings.
fn link_icon(painter: &egui::Painter, rect: Rect, color: Color32, hollow: Option<Color32>) {
    let reach = vec2(4.5, 0.0);
    let ends = [rect.center() - reach, rect.center() + reach];
    painter.line_segment(ends, Stroke::new(1.2, color));
    for end in ends {
        match hollow {
            Some(inside) => {
                painter.circle(end, 2.6, inside, Stroke::new(1.2, color));
            }
            None => {
                painter.circle_filled(end, 2.8, color);
            }
        }
    }
}

/// The description of the selected connection or service, in a box under
/// its icon or box.
pub(super) fn note(
    painter: &egui::Painter,
    icon: Rect,
    note: Option<&Note>,
    palette: Palette,
    foundation: bool,
) {
    let (text, color) = match note {
        Some(Note::Ready(text, _)) => (text.as_str(), palette.text),
        Some(Note::Pending) => ("Describing this connection", palette.text_secondary),
        Some(Note::Failed) => ("No description available", palette.text_secondary),
        Some(Note::None) | None => return,
    };
    let bounds = painter.clip_rect().shrink(4.0);
    let width = (bounds.width() - 12.0).clamp(
        1.0,
        if foundation {
            NOTE_WIDTH + 50.0
        } else {
            NOTE_WIDTH
        },
    );
    let galley = painter.layout(text.to_owned(), FontId::proportional(11.0), color, width);
    let size = galley.size() + vec2(12.0, 8.0);
    let mut rect = Rect::from_min_size(
        egui::pos2(icon.center().x - size.x / 2.0, icon.bottom() + 4.0),
        size,
    );
    // Keep the box inside the map: slide it sideways, and put it above the
    // icon if there is no room below.
    let slide = (bounds.left() - rect.left()).max(0.0) - (rect.right() - bounds.right()).max(0.0);
    rect = rect.translate(vec2(slide, 0.0));
    if rect.bottom() > bounds.bottom() {
        rect = rect.translate(vec2(0.0, icon.top() - 4.0 - rect.bottom()));
    }
    painter.rect(
        rect,
        4.0,
        palette.surface,
        Stroke::new(1.0, palette.accent),
        egui::StrokeKind::Inside,
    );
    painter.galley(rect.min + vec2(6.0, 4.0), galley, color);
}

fn incident(view: &View, edge: &Edge, node: usize) -> bool {
    [edge.from, edge.to]
        .into_iter()
        .any(|end| end == node || view.nodes[end].parent == Some(node))
}

pub(super) fn tooltip(
    ui: &mut egui::Ui,
    project: &Project,
    view: &View,
    id: usize,
    palette: Palette,
) {
    const PREVIEW: usize = 4;
    let edge = &view.edges[id];
    ui.visuals_mut().override_text_color = Some(palette.text);
    ui.strong(format!(
        "{} · {}",
        view.edge_caption(id),
        view.edge_count(id)
    ));
    for &reference in edge.references.iter().take(PREVIEW) {
        ui.monospace(project.reference_label(reference, &view.nodes[edge.to].scope.name));
    }
    if edge.count() > PREVIEW {
        ui.label(format!("Select to see all {}", view.edge_count(id)));
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Body, Camera, Projection};
    use super::*;

    #[test]
    fn a_stroke_crossing_a_card_is_clipped_only_behind_its_face() {
        let camera = Camera {
            yaw: 0.0,
            pitch: 0.0,
            ..Camera::default()
        };
        let projection = Projection::new(camera, Pos2::ZERO, 20.0, 40.0);
        let body = Body::solid(Default::default(), 1.0);
        let card = BoxShape::new(0, body, &projection);
        let front_depth = projection.perspective(body.half.z);
        let a = Vertex {
            pos: Pos2::new(-60.0, 0.0),
            depth: front_depth - 0.2,
        };
        let b = Vertex {
            pos: Pos2::new(60.0, 0.0),
            depth: front_depth + 0.2,
        };
        let mut strokes = Vec::new();
        visible_strokes(&[a, b], &[&card], &mut strokes);
        assert_eq!(strokes.len(), 2);
        assert!((strokes[0][1].x - card.bounds.left()).abs() < 0.001);
        assert!(strokes[1][0].x.abs() < 0.02);
        let connection = Connection {
            id: 0,
            curve: [a.pos, Pos2::ZERO, b.pos],
            strokes,
        };
        assert!(card.depth_at(Pos2::new(-15.0, 0.0)).is_some());
        assert!(card.depth_at(Pos2::new(15.0, 0.0)).is_some());
        assert_eq!(
            pick(
                std::slice::from_ref(&connection),
                Pos2::new(-15.0, 0.0),
                3.0
            ),
            None
        );
        assert_eq!(pick(&[connection], Pos2::new(15.0, 0.0), 3.0), Some(0));
    }
}
