use std::sync::Arc;

use eframe::egui::{self, Color32, FontId, Pos2, Rect, Sense, Shape, Stroke, Vec2, vec2};

use crate::theme::Palette;

use super::Selection;
use super::layout::{self, Point};
use super::project::{FileCard, Kind, Node, View, quantity};

pub(super) struct Scene {
    bodies: Vec<Body>,
    camera: Camera,
    drag_pivot: Option<Point>,
    home: Camera,
    distance: f32,
    floor: f32,
    fit: Rect,
}

#[derive(Clone, Copy)]
struct Camera {
    yaw: f32,
    pitch: f32,
    zoom: f32,
    offset: Vec2,
    focus: Point,
}

impl Default for Camera {
    fn default() -> Self {
        Self {
            yaw: -0.35,
            pitch: 0.57,
            zoom: 1.0,
            offset: Vec2::ZERO,
            focus: Point::default(),
        }
    }
}

impl Camera {
    fn zoom_at(&mut self, factor: f32, anchor: Vec2) {
        let new_zoom = (self.zoom * factor).clamp(0.5, 4.0);
        let ratio = new_zoom / self.zoom;
        self.offset = anchor + (self.offset - anchor) * ratio;
        self.zoom = new_zoom;
    }

    fn orientation(self) -> Orientation {
        Orientation {
            yaw: self.yaw.sin_cos(),
            pitch: self.pitch.sin_cos(),
        }
    }

    fn orbit(&mut self, delta: Vec2, pivot: Point) {
        let anchor = self.orientation().to_view(pivot - self.focus);
        self.yaw = (self.yaw + delta.x * 0.009).rem_euclid(std::f32::consts::TAU);
        self.pitch = (self.pitch + delta.y * 0.008).clamp(-1.47, 1.47);
        // Keep the pivot in the same place relative to the camera, including its
        // depth. This rotates the camera around the point the user grabbed.
        self.focus = pivot - self.orientation().to_world(anchor);
    }
}

#[derive(Clone, Copy)]
struct Orientation {
    yaw: (f32, f32),
    pitch: (f32, f32),
}

impl Orientation {
    fn to_view(self, point: Point) -> Point {
        let (sy, cy) = self.yaw;
        let (sp, cp) = self.pitch;
        let x = cy * point.x + sy * point.z;
        let z = cy * point.z - sy * point.x;
        Point::new(x, cp * point.y - sp * z, cp * z + sp * point.y)
    }

    fn to_world(self, point: Point) -> Point {
        let (sy, cy) = self.yaw;
        let (sp, cp) = self.pitch;
        let y = cp * point.y + sp * point.z;
        let z = cp * point.z - sp * point.y;
        Point::new(cy * point.x - sy * z, y, sy * point.x + cy * z)
    }
}

struct Projection {
    center: Pos2,
    scale: f32,
    distance: f32,
    orientation: Orientation,
    focus: Point,
}

impl Projection {
    fn new(camera: Camera, center: Pos2, scale: f32, distance: f32) -> Self {
        Self {
            center,
            scale,
            distance,
            orientation: camera.orientation(),
            focus: camera.focus,
        }
    }

    fn project(&self, point: Point) -> (Pos2, f32) {
        let view = self.orientation.to_view(point - self.focus);
        let perspective = self.distance / (self.distance - view.z).max(self.distance * 0.05);
        let screen = self.center + (self.scale * perspective) * vec2(view.x, -view.y);
        (screen, view.z)
    }

    fn orbit_pivot(&self, screen: Pos2, bodies: &[Body]) -> Point {
        let local = (screen - self.center) / self.scale;
        let on_focus_plane = self.focus
            + self
                .orientation
                .to_world(Point::new(local.x, -local.y, 0.0));
        let eye = self.focus
            + self
                .orientation
                .to_world(Point::new(0.0, 0.0, self.distance));
        let ray = on_focus_plane - eye;
        let hit = |enclosure| {
            bodies
                .iter()
                .filter(|body| body.enclosure == enclosure)
                .filter_map(|body| body.ray_entry(eye, ray))
                .filter(|&t| t > 0.05)
                .min_by(f32::total_cmp)
        };
        // Prefer a solid file face when both the file and its enclosure are
        // under the pointer. Empty space uses the plane through the focus.
        hit(false)
            .or_else(|| hit(true))
            .map_or(on_focus_plane, |t| eye + ray * t)
    }
}

const NODE_TITLE_SIZE: f32 = 12.0;
const NODE_DETAIL_SIZE: f32 = 10.0;
const BOX_HALF: Point = Point::new(1.52, 1.10, 1.04);
const MAX_THICKNESS_LINES: usize = 1_000;

fn file_half_depth(lines: usize) -> f32 {
    let lines = lines.min(MAX_THICKNESS_LINES) as f32;
    let scale = (lines / 20.0).ln_1p() / (MAX_THICKNESS_LINES as f32 / 20.0).ln_1p();
    0.075 + 0.97 * scale
}

#[derive(Clone, Copy)]
struct Body {
    center: Point,
    half: Point,
    enclosure: bool,
}

impl Body {
    fn solid(center: Point, size: f32) -> Self {
        Self {
            center,
            half: BOX_HALF * size,
            enclosure: false,
        }
    }

    fn for_node(front: Point, size: f32, node: &Node) -> Self {
        let Some(file) = &node.file else {
            return Self::solid(front, size);
        };
        let half = Point::new(1.86, 2.16, file_half_depth(file.lines.unwrap_or(0))) * size;
        // Extrude back from the same front plane, regardless of line count.
        let center = front - Point::new(0.0, 0.0, half.z);
        Self {
            center,
            half,
            enclosure: false,
        }
    }

    fn corners(self) -> [Point; 8] {
        let Point { x, y, z } = self.half;
        [
            Point::new(-x, -y, -z),
            Point::new(x, -y, -z),
            Point::new(x, -y, z),
            Point::new(-x, -y, z),
            Point::new(-x, y, -z),
            Point::new(x, y, -z),
            Point::new(x, y, z),
            Point::new(-x, y, z),
        ]
        .map(|offset| self.center + offset)
    }

    fn ray_entry(self, origin: Point, ray: Point) -> Option<f32> {
        let low = self.center - self.half - origin;
        let high = self.center + self.half - origin;
        let mut near = 0.0_f32;
        let mut far = f32::INFINITY;
        for (a, b, direction) in [
            (low.x, high.x, ray.x),
            (low.y, high.y, ray.y),
            (low.z, high.z, ray.z),
        ] {
            if direction.abs() < 0.0001 {
                if a > 0.0 || b < 0.0 {
                    return None;
                }
            } else {
                let t0 = a / direction;
                let t1 = b / direction;
                near = near.max(t0.min(t1));
                far = far.min(t0.max(t1));
                if near > far {
                    return None;
                }
            }
        }
        Some(near)
    }

    fn enclosing(children: &[Body]) -> Self {
        let mut low = children[0].center - children[0].half;
        let mut high = children[0].center + children[0].half;
        for child in &children[1..] {
            let a = child.center - child.half;
            let b = child.center + child.half;
            low = Point::new(low.x.min(a.x), low.y.min(a.y), low.z.min(a.z));
            high = Point::new(high.x.max(b.x), high.y.max(b.y), high.z.max(b.z));
        }
        Self {
            center: (low + high) * 0.5,
            half: (high - low) * 0.5 + Point::new(0.35, 0.28, 0.35),
            enclosure: true,
        }
    }
}

const BOX_EDGES: [(usize, usize); 12] = [
    (0, 1),
    (1, 2),
    (2, 3),
    (3, 0),
    (4, 5),
    (5, 6),
    (6, 7),
    (7, 4),
    (0, 4),
    (1, 5),
    (2, 6),
    (3, 7),
];

const SIDES: [([usize; 4], f32); 6] = [
    ([0, 1, 2, 3], 0.23),
    ([0, 4, 5, 1], 0.24),
    ([1, 5, 6, 2], 0.21),
    ([2, 6, 7, 3], 0.27),
    ([3, 7, 4, 0], 0.22),
    ([4, 7, 6, 5], 0.11),
];

struct Face {
    polygon: [Pos2; 4],
    shade: f32,
}

impl Face {
    fn visible(&self) -> bool {
        let [a, b, _, d] = self.polygon;
        cross(b - a, d - a) < -0.001
    }
}

struct BoxShape {
    id: usize,
    center: Pos2,
    depth: f32,
    bounds: Rect,
    faces: [Face; 6],
    corners: [Pos2; 8],
    enclosure: bool,
}

impl BoxShape {
    fn new(id: usize, body: Body, projection: &Projection) -> Self {
        let corners = body.corners().map(|point| projection.project(point).0);
        let bounds = Rect::from_points(&corners);
        let (center, depth) = projection.project(body.center);
        let faces = SIDES.map(|(ids, shade)| Face {
            polygon: ids.map(|id| corners[id]),
            shade,
        });
        Self {
            id,
            center,
            depth,
            bounds,
            faces,
            corners,
            enclosure: body.enclosure,
        }
    }

    fn outline_contains(&self, pos: Pos2) -> bool {
        self.bounds.expand(5.0).contains(pos)
            && BOX_EDGES
                .iter()
                .any(|&(a, b)| segment_distance(pos, self.corners[a], self.corners[b]) <= 5.0)
    }

    fn contains(&self, pos: Pos2) -> bool {
        self.bounds.contains(pos)
            && self.faces.iter().filter(|face| face.visible()).any(|face| {
                let crosses = std::array::from_fn::<_, 4, _>(|i| {
                    let start = face.polygon[i];
                    let edge = face.polygon[(i + 1) % 4] - start;
                    let point = pos - start;
                    cross(edge, point)
                });
                crosses.iter().all(|&cross| cross >= 0.0)
                    || crosses.iter().all(|&cross| cross <= 0.0)
            })
    }

    fn port(&self, toward: Pos2) -> Pos2 {
        let dir = (toward - self.center).normalized();
        let mut distance = 0.0_f32;
        for face in self.faces.iter().filter(|face| face.visible()) {
            for i in 0..4 {
                let start = face.polygon[i];
                let side = face.polygon[(i + 1) % 4] - start;
                let denominator = cross(dir, side);
                if denominator.abs() < 0.001 {
                    continue;
                }
                let delta = start - self.center;
                let t = cross(delta, side) / denominator;
                let u = cross(delta, dir) / denominator;
                if (0.0..=1.0).contains(&u) {
                    distance = distance.max(t);
                }
            }
        }
        self.center + dir * (distance + 3.0)
    }
}

fn cross(a: Vec2, b: Vec2) -> f32 {
    a.x * b.y - a.y * b.x
}

impl Scene {
    pub fn new(view: &View) -> Self {
        let bodies = grouped_bodies(view);
        let radius = bodies
            .iter()
            .map(|body| body.center.length() + body.half.length())
            .fold(0.0, f32::max);
        let distance = 22.0 + radius * 3.0;
        let floor = bodies
            .iter()
            .map(|body| body.center.y - body.half.y)
            .fold(0.0, f32::min)
            - 0.8;
        let (home, fit) = initial_view(&bodies, distance);
        Self {
            bodies,
            camera: home,
            drag_pivot: None,
            home,
            distance,
            floor,
            fit,
        }
    }

    pub fn reset(&mut self) {
        self.camera = self.home;
        self.drag_pivot = None;
    }

    fn projection(&self, rect: Rect) -> Projection {
        let scale = ((rect.width() - 32.0) / self.fit.width())
            .min((rect.height() - 82.0) / self.fit.height())
            .clamp(5.0, 94.0)
            * self.camera.zoom;
        Projection::new(
            self.camera,
            rect.center() + self.camera.offset - scale * self.fit.center().to_vec2(),
            scale,
            self.distance,
        )
    }

    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        view: &View,
        selected: Option<Selection>,
        rect: Rect,
        cover: Option<Rect>,
    ) -> Option<Interaction> {
        let response = ui.interact(
            rect,
            ui.scope_id().with("code_map_orbit"),
            Sense::click_and_drag(),
        );
        let primary = egui::PointerButton::Primary;
        if !response.is_pointer_button_down_on() || !ui.input(|input| input.pointer.primary_down())
        {
            self.drag_pivot = None;
        } else if self.drag_pivot.is_none() {
            let press = ui.input(|input| input.pointer.press_origin()).map(|pos| {
                ui.ctx()
                    .layer_transform_from_global(ui.layer_id())
                    .map_or(pos, |transform| transform * pos)
            });
            self.drag_pivot = press
                .filter(|&pos| rect.contains(pos) && cover.is_none_or(|cover| !cover.contains(pos)))
                .map(|pos| self.projection(rect).orbit_pivot(pos, &self.bodies));
        }
        if response.dragged_by(primary)
            && let Some(pivot) = self.drag_pivot
        {
            self.camera.orbit(response.drag_motion(), pivot);
        }
        let hover = response
            .hover_pos()
            .filter(|&pos| cover.is_none_or(|cover| !cover.contains(pos)));
        if self.drag_pivot.is_none()
            && let Some(pos) = hover
        {
            let scroll = ui.input(|input| input.smooth_scroll_delta.y);
            if scroll != 0.0 {
                self.camera
                    .zoom_at((scroll * 0.003).exp(), pos - rect.center());
            }
        }
        let painter = ui.painter_at(rect);
        let palette = Palette::for_ui(ui);
        let projection = self.projection(rect);
        draw_floor(&painter, &projection, palette, self.floor, &self.bodies);

        let mut boxes: Vec<_> = self
            .bodies
            .iter()
            .enumerate()
            .map(|(id, &body)| BoxShape::new(id, body, &projection))
            .collect();
        let headers: Vec<_> = boxes
            .iter()
            .filter(|shape| shape.enclosure)
            .filter_map(|shape| {
                EnclosureLabel::new(&painter, shape, &view.nodes[shape.id], palette, rect)
            })
            .collect();

        let mut connections = Vec::new();
        for (id, edge) in view.edges.iter().enumerate() {
            let reverse = view
                .edges
                .iter()
                .any(|other| other.from == edge.to && other.to == edge.from);
            let Some(curve) = connection_curve(&boxes[edge.from], &boxes[edge.to], reverse) else {
                continue;
            };
            let relevant = match selected {
                Some(Selection::Node(node)) => [edge.from, edge.to]
                    .iter()
                    .any(|&end| end == node || view.nodes[end].parent == Some(node)),
                Some(Selection::Edge(edge)) => edge == id,
                None => true,
            };
            let anchor = curve_at(curve, 0.5);
            let label = (relevant
                && !boxes
                    .iter()
                    .any(|shape| !shape.enclosure && shape.contains(anchor))
                && !headers.iter().any(|header| header.rect.contains(anchor)))
            .then(|| {
                let text = quantity(edge.count(), "import", "imports");
                let galley = painter.layout_no_wrap(text, FontId::proportional(12.0), palette.text);
                let rect = Rect::from_center_size(anchor, galley.size() + vec2(12.0, 4.0));
                (rect, galley)
            });
            connections.push(Connection {
                id,
                curve,
                label,
                relevant,
            });
        }

        boxes.sort_by(|a, b| a.depth.total_cmp(&b.depth));
        let hovered = hover.and_then(|pos| {
            headers
                .iter()
                .rev()
                .find(|header| header.rect.contains(pos))
                .map(|header| Selection::Node(header.id))
                .or_else(|| {
                    boxes
                        .iter()
                        .rev()
                        .find(|shape| !shape.enclosure && shape.contains(pos))
                        .map(|shape| Selection::Node(shape.id))
                })
                .or_else(|| pick_connection(&connections, pos).map(Selection::Edge))
                .or_else(|| {
                    boxes
                        .iter()
                        .rev()
                        .find(|shape| shape.enclosure && shape.outline_contains(pos))
                        .map(|shape| Selection::Node(shape.id))
                })
        });
        let node_active =
            |id| selected == Some(Selection::Node(id)) || hovered == Some(Selection::Node(id));
        for shape in boxes.iter().filter(|shape| shape.enclosure) {
            draw_enclosure(&painter, shape, palette, node_active(shape.id));
        }
        for connection in &connections {
            let active = selected == Some(Selection::Edge(connection.id))
                || hovered == Some(Selection::Edge(connection.id));
            let color = if connection.relevant || active {
                palette.accent
            } else {
                palette.baseline
            };
            let width = if active {
                2.8
            } else if connection.relevant {
                1.5
            } else {
                1.0
            };
            draw_edge(&painter, connection.curve, Stroke::new(width, color));
        }
        let active_edge = match selected.or(hovered) {
            Some(Selection::Edge(id)) => view.edges.get(id),
            _ => None,
        };
        for shape in boxes.iter().filter(|shape| !shape.enclosure) {
            let active = node_active(shape.id)
                || active_edge.is_some_and(|edge| edge.from == shape.id || edge.to == shape.id);
            draw_box(&painter, shape, &view.nodes[shape.id], palette, active);
        }

        for connection in connections {
            let Some((chip, galley)) = connection.label else {
                continue;
            };
            let active = hovered == Some(Selection::Edge(connection.id))
                || selected == Some(Selection::Edge(connection.id));
            let outline = if active { palette.accent } else { palette.grid };
            painter.rect(
                chip,
                4.0,
                palette.surface,
                Stroke::new(1.0, outline),
                egui::StrokeKind::Inside,
            );
            painter.galley(chip.center() - galley.size() * 0.5, galley, palette.text);
        }

        for header in headers {
            let active = node_active(header.id);
            header.draw(&painter, palette, active);
        }

        if response.dragged() {
            response.clone().on_hover_cursor(egui::CursorIcon::Grabbing);
        } else {
            let cursor = if hovered.is_some() {
                egui::CursorIcon::PointingHand
            } else {
                egui::CursorIcon::Grab
            };
            response.clone().on_hover_cursor(cursor);
        }
        if response.clicked() {
            Some(Interaction {
                selection: hovered?,
                open: response.double_clicked() || response.triple_clicked(),
                pointer: hover?,
            })
        } else {
            None
        }
    }
}

pub(super) struct Interaction {
    pub selection: Selection,
    pub open: bool,
    pub pointer: Pos2,
}

fn grouped_bodies(view: &View) -> Vec<Body> {
    let centers = layout::positions(view.group_count, &view.group_edges);
    let spread = if view.nodes.len() > view.group_count {
        1.30
    } else {
        1.0
    };
    let mut bodies: Vec<_> = centers
        .into_iter()
        .zip(&view.nodes)
        .map(|(center, node)| Body::for_node(center * spread, 1.0, node))
        .collect();
    let mut members = vec![Vec::new(); view.group_count];
    for node in &view.nodes[view.group_count..] {
        let parent = node.parent.unwrap();
        members[parent].push(bodies.len());
        bodies.push(Body::for_node(bodies[parent].center, 0.82, node));
    }
    for (parent, children) in members
        .iter()
        .enumerate()
        .filter(|(_, children)| !children.is_empty())
    {
        let count = children.len();
        let mut group = Vec::with_capacity(count);
        for (index, &child) in children.iter().enumerate() {
            let x = match count {
                1 => 0.0,
                _ if index % 2 == 0 => -1.68,
                _ => 1.68,
            };
            let z = if count < 3 {
                0.0
            } else if index < 2 {
                -1.18
            } else {
                1.18
            };
            bodies[child].center = bodies[child].center + Point::new(x, 0.0, z);
            group.push(bodies[child]);
        }
        bodies[parent] = Body::enclosing(&group);
    }
    bodies
}

fn initial_view(bodies: &[Body], distance: f32) -> (Camera, Rect) {
    let default = Camera::default();
    let mut best = (default, Rect::from_center_size(Pos2::ZERO, vec2(3.5, 2.5)));
    let mut best_score = f32::NEG_INFINITY;

    // Choose an opening angle with clear projected gaps between the boxes.
    for pitch in [default.pitch, 0.41, 0.74] {
        // Start on the side of the scene where the fixed file fronts are visible.
        for yaw in [default.yaw, -0.65, -0.12, 0.14, 0.40, 0.65] {
            let camera = Camera {
                yaw,
                pitch,
                ..default
            };
            let projection = Projection::new(camera, Pos2::ZERO, 1.0, distance);
            let projected: Vec<_> = bodies
                .iter()
                .enumerate()
                .map(|(id, &body)| BoxShape::new(id, body, &projection))
                .collect();
            let Some(total) = projected
                .iter()
                .map(|shape| shape.bounds)
                .reduce(|a, b| a.union(b))
            else {
                continue;
            };
            let bounds: Vec<_> = projected
                .iter()
                .filter(|shape| !shape.enclosure)
                .map(|shape| shape.bounds)
                .collect();
            let mut separation = 10.0_f32;
            for (index, a) in bounds.iter().enumerate() {
                for b in &bounds[index + 1..] {
                    let delta = (a.center() - b.center()).abs();
                    let gap = delta - (a.size() + b.size()) * 0.5;
                    separation = separation.min(gap.x.max(gap.y));
                }
            }
            let score = separation
                - total.width().max(total.height() * 1.65) * 0.13
                - (pitch - default.pitch).abs() * 0.75;
            if score > best_score {
                best_score = score;
                best = (camera, total);
            }
        }
    }
    best
}

fn draw_floor(
    painter: &egui::Painter,
    projection: &Projection,
    palette: Palette,
    floor: f32,
    bodies: &[Body],
) {
    let extent = bodies
        .iter()
        .map(|body| body.center.x.abs().max(body.center.z.abs()) + body.half.x.max(body.half.z))
        .fold(4.0, f32::max)
        + 3.0;
    let limit = (extent / 2.0).ceil() as i32;
    let stroke = Stroke::new(1.0, palette.plane.lerp_to_gamma(palette.grid, 0.56));
    for i in -limit..=limit {
        let n = i as f32 * 2.0;
        for (start, end) in [
            (Point::new(n, floor, -extent), Point::new(n, floor, extent)),
            (Point::new(-extent, floor, n), Point::new(extent, floor, n)),
        ] {
            painter.line_segment(
                [projection.project(start).0, projection.project(end).0],
                stroke,
            );
        }
    }
    for body in bodies.iter().filter(|body| !body.enclosure) {
        let point = body.center;
        let foot = projection.project(Point::new(point.x, floor, point.z)).0;
        let base = projection
            .project(point + Point::new(0.0, -body.half.y, 0.0))
            .0;
        let color = palette.plane.lerp_to_gamma(palette.baseline, 0.68);
        painter.line_segment([foot, base], Stroke::new(1.0, color));
        painter.circle_filled(foot, 2.3, color);
    }
}

struct Connection {
    id: usize,
    curve: [Pos2; 3],
    label: Option<(Rect, Arc<egui::Galley>)>,
    relevant: bool,
}

fn pick_connection(connections: &[Connection], pos: Pos2) -> Option<usize> {
    if let Some(connection) = connections.iter().rev().find(|connection| {
        connection
            .label
            .as_ref()
            .is_some_and(|(rect, _)| rect.contains(pos))
    }) {
        return Some(connection.id);
    }

    connections
        .iter()
        .filter_map(|connection| {
            // The curve bends only slightly. A short polyline is enough for a
            // generous hit area while preserving the canvas's drag behavior.
            let mut last = connection.curve[0];
            let mut nearest = f32::INFINITY;
            for step in 1..=12 {
                let next = curve_at(connection.curve, step as f32 / 12.0);
                nearest = nearest.min(segment_distance(pos, last, next));
                last = next;
            }
            (nearest <= 7.0).then_some((nearest, connection.id))
        })
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, id)| id)
}

fn segment_distance(pos: Pos2, start: Pos2, end: Pos2) -> f32 {
    let segment = end - start;
    let along = ((pos - start).dot(segment) / segment.length_sq().max(0.001)).clamp(0.0, 1.0);
    pos.distance(start + segment * along)
}

fn curve_at([start, control, end]: [Pos2; 3], t: f32) -> Pos2 {
    start.lerp(control, t).lerp(control.lerp(end, t), t)
}

fn connection_curve(from: &BoxShape, to: &BoxShape, reverse: bool) -> Option<[Pos2; 3]> {
    let delta = to.center - from.center;
    let normal = vec2(-delta.y, delta.x).normalized();
    let anchor = from.center + delta * 0.5 + normal * if reverse { 30.0 } else { 13.0 };
    let start = from.port(anchor);
    let end = to.port(anchor);
    let control = anchor + normal * if reverse { 20.0 } else { 8.0 };
    ((end - start).length() >= 8.0).then_some([start, control, end])
}

fn draw_edge(painter: &egui::Painter, curve: [Pos2; 3], stroke: Stroke) {
    painter.add(egui::epaint::QuadraticBezierShape::from_points_stroke(
        curve,
        false,
        Color32::TRANSPARENT,
        stroke,
    ));
    let [_, control, end] = curve;
    let direction = (end - control).normalized();
    let side = vec2(-direction.y, direction.x);
    painter.add(Shape::convex_polygon(
        vec![
            end,
            end - direction * 8.0 + side * 3.3,
            end - direction * 8.0 - side * 3.3,
        ],
        stroke.color,
        Stroke::NONE,
    ));
}

fn draw_enclosure(painter: &egui::Painter, shape: &BoxShape, palette: Palette, active: bool) {
    let color = if active {
        palette.accent
    } else {
        palette.text_secondary
    };
    for (a, b) in BOX_EDGES {
        let front = SIDES.iter().zip(&shape.faces).any(|((corners, _), face)| {
            corners.contains(&a) && corners.contains(&b) && face.visible()
        });
        let dots = if front {
            color
        } else {
            color.gamma_multiply(0.45)
        };
        let radius = if active { 1.55 } else { 1.1 };
        painter.extend(Shape::dotted_line(
            &[shape.corners[a], shape.corners[b]],
            dots,
            5.5,
            radius,
        ));
    }
}

struct EnclosureLabel {
    id: usize,
    rect: Rect,
    title: Arc<egui::Galley>,
    detail: Arc<egui::Galley>,
}

impl EnclosureLabel {
    fn new(
        painter: &egui::Painter,
        shape: &BoxShape,
        node: &Node,
        palette: Palette,
        viewport: Rect,
    ) -> Option<Self> {
        if !shape.bounds.intersects(viewport) {
            return None;
        }
        let width = (viewport.width() - 12.0).min(148.0);
        if width < 30.0 {
            return None;
        }
        let title = face_label(
            painter,
            &node.scope.name,
            NODE_TITLE_SIZE,
            palette.text,
            width,
            1,
        );
        let detail = face_label(
            painter,
            description(node),
            NODE_DETAIL_SIZE,
            palette.text_secondary,
            width,
            2,
        );
        let size = vec2(
            title.size().x.max(detail.size().x) + 10.0,
            title.size().y + detail.size().y + 6.0,
        );
        let x = shape.bounds.center().x.clamp(
            viewport.left() + size.x * 0.5,
            viewport.right() - size.x * 0.5,
        );
        let y = (shape.bounds.top() - size.y + 3.0).max(viewport.top());
        let rect = Rect::from_min_size(Pos2::new(x - size.x * 0.5, y), size);
        Some(Self {
            id: shape.id,
            rect,
            title,
            detail,
        })
    }

    fn draw(self, painter: &egui::Painter, palette: Palette, active: bool) {
        let border = if active {
            palette.accent
        } else {
            palette.baseline
        };
        painter.rect(
            self.rect,
            4.0,
            palette.surface,
            Stroke::new(1.0, border),
            egui::StrokeKind::Inside,
        );
        let title_pos = self.rect.center_top() + vec2(0.0, 3.0);
        let detail_pos = title_pos + vec2(0.0, self.title.size().y);
        painter.galley(title_pos, self.title, palette.text);
        painter.galley(detail_pos, self.detail, palette.text_secondary);
    }
}

fn draw_box(
    painter: &egui::Painter,
    shape: &BoxShape,
    node: &Node,
    palette: Palette,
    active: bool,
) {
    let tint = match node.kind {
        Kind::File(_) => palette.baseline,
        Kind::Folder => palette.accent,
        Kind::Group => palette.text_secondary,
    };
    let outline = Stroke::new(
        if active { 1.7 } else { 1.0 },
        if active {
            palette.accent
        } else {
            palette.baseline
        },
    );
    for (index, face) in shape
        .faces
        .iter()
        .enumerate()
        .filter(|(_, face)| face.visible())
    {
        let tone = if node.file.is_some() && index == 3 {
            0.015
        } else {
            face.shade
        } + if active { 0.12 } else { 0.0 };
        painter.add(Shape::convex_polygon(
            face.polygon.to_vec(),
            palette.surface.lerp_to_gamma(tint, tone),
            outline,
        ));
    }
    if let Some(file) = &node.file {
        if shape.faces[3].visible()
            && let Some(front) = LabelPlane::new([6, 7, 3, 2].map(|i| shape.corners[i]))
        {
            front.draw_page(painter, node, file, palette);
        }
        if file.lines.is_some_and(|lines| lines > MAX_THICKNESS_LINES) {
            for (face, corners) in [(2, [5, 6, 2, 1]), (4, [7, 4, 0, 3])] {
                if shape.faces[face].visible()
                    && let Some(side) = LabelPlane::new(corners.map(|i| shape.corners[i]))
                {
                    side.draw_overflow(painter, palette.text);
                }
            }
        }
        return;
    }
    // Label the broadest vertical face visible from the current angle.
    const FRONT_CORNERS: [[usize; 4]; 4] = [[4, 5, 1, 0], [5, 6, 2, 1], [6, 7, 3, 2], [7, 4, 0, 3]];
    let front = FRONT_CORNERS
        .into_iter()
        .enumerate()
        .filter(|(i, _)| shape.faces[i + 1].visible())
        .filter_map(|(_, corners)| LabelPlane::new(corners.map(|i| shape.corners[i])))
        .max_by(|a, b| a.usable_area().total_cmp(&b.usable_area()));
    if let Some(front) = front {
        front.draw(painter, node, palette.text);
    }
}

fn description(node: &Node) -> &str {
    if node.summary.is_empty() {
        &node.fallback
    } else {
        &node.summary
    }
}

struct LabelPlane {
    center: Pos2,
    across: Vec2,
    down: Vec2,
    width: f32,
    height: f32,
}

impl LabelPlane {
    fn new([tl, tr, br, bl]: [Pos2; 4]) -> Option<Self> {
        // The axes carry the face's angle and shear. Unit screen-space
        // lengths keep the glyphs the same size when the camera zooms.
        let mut across = ((tr - tl) + (br - bl)).normalized();
        let down = ((bl - tl) + (br - tr)).normalized();
        if across.x < 0.0 {
            across = -across;
        }
        let determinant = cross(across, down);
        if determinant.abs() < 0.25 {
            return None;
        }
        let center = tl.lerp(br, 0.5).lerp(tr.lerp(bl, 0.5), 0.5);
        // Use the tightest corner distances in this basis so the label stays
        // inside the face even when its far edge is smaller in perspective.
        let mut half_width = f32::INFINITY;
        let mut half_height = f32::INFINITY;
        for corner in [tl, tr, br, bl] {
            let delta = corner - center;
            half_width = half_width.min((cross(delta, down) / determinant).abs());
            half_height = half_height.min((cross(across, delta) / determinant).abs());
        }
        Some(Self {
            center,
            across,
            down,
            width: half_width * 2.0 - 6.0,
            height: half_height * 2.0 - 4.0,
        })
    }

    fn usable_area(&self) -> f32 {
        self.width.max(0.0) * self.height.max(0.0)
    }

    fn draw_page(&self, painter: &egui::Painter, node: &Node, file: &FileCard, palette: Palette) {
        if self.width < NODE_TITLE_SIZE {
            return;
        }
        let title = aligned_face_label(
            painter,
            &node.scope.name,
            NODE_TITLE_SIZE,
            palette.text,
            self.width,
            1,
            egui::Align::Min,
        );
        if title.rect.height() > self.height {
            return;
        }

        let gap = 2.0;
        let indent = 6.0;
        let top = -self.height * 0.5;
        let right = self.width * 0.5;
        let remaining = self.height - title.rect.height() - gap;
        let text = if node.summary.is_empty() {
            &file.preview
        } else {
            &node.summary
        };
        let body_rows =
            painter.fonts_mut(|fonts| fonts.row_height(&FontId::proportional(NODE_DETAIL_SIZE)));
        let reserve = if text.is_empty() {
            0.0
        } else {
            body_rows + gap
        };
        let footer = page_footer(
            painter,
            file,
            palette.text_secondary,
            self.width,
            remaining - reserve,
        )
        .or_else(|| page_footer(painter, file, palette.text_secondary, self.width, remaining))
        .or_else(|| {
            let lines = line_count(file);
            let galley = aligned_face_label(
                painter,
                &lines,
                8.5,
                palette.text_secondary,
                self.width,
                1,
                egui::Align::Max,
            );
            (!galley.elided && galley.rect.height() <= remaining).then_some(galley)
        });
        let footer_height = footer
            .as_ref()
            .map_or(0.0, |galley| galley.rect.height() + gap);
        let body_height = remaining - footer_height;
        let title_height = title.rect.height();
        let title_pos = vec2(-right + title.rect.width() * 0.5, top + title_height * 0.5);
        paint_face_text(painter, title, palette.text, self, title_pos);

        let max_rows = ((body_height / body_rows) as usize).min(4);
        if let Some(body) = (1..=max_rows)
            .rev()
            .map(|lines| {
                aligned_face_label(
                    painter,
                    text,
                    NODE_DETAIL_SIZE,
                    palette.text,
                    (self.width - indent).max(0.0),
                    lines,
                    egui::Align::Min,
                )
            })
            .find(|galley| galley.rect.height() <= body_height && !galley.is_empty())
        {
            let center = vec2(
                -right + indent + body.rect.width() * 0.5,
                top + title_height + gap + body.rect.height() * 0.5,
            );
            paint_face_text(painter, body, palette.text, self, center);
        }
        if let Some(footer) = footer {
            let center = vec2(
                right - footer.rect.width() * 0.5,
                -top - footer.rect.height() * 0.5,
            );
            paint_face_text(painter, footer, palette.text_secondary, self, center);
        }
    }

    fn draw_overflow(&self, painter: &egui::Painter, color: Color32) {
        let galley = face_label(painter, "…", 9.0, color, self.width.max(7.0), 1);
        if !galley.elided
            && galley.rect.width() <= self.width + 3.0
            && galley.rect.height() <= self.height
        {
            paint_face_text(painter, galley, color, self, Vec2::ZERO);
        }
    }

    fn draw(&self, painter: &egui::Painter, node: &Node, color: Color32) {
        if self.width < NODE_TITLE_SIZE {
            return;
        }
        let title = face_label(
            painter,
            &node.scope.name,
            NODE_TITLE_SIZE,
            color,
            self.width,
            1,
        );
        let title_height = title.rect.height();
        if title_height > self.height {
            return;
        }
        let gap = 2.0;
        let remaining = self.height - title_height - gap;
        let font = FontId::proportional(NODE_DETAIL_SIZE);
        let row_height = painter.fonts_mut(|fonts| fonts.row_height(&font));
        let max_rows = ((remaining / row_height) as usize).min(3);
        let detail = (1..=max_rows)
            .rev()
            .map(|rows| {
                face_label(
                    painter,
                    description(node),
                    NODE_DETAIL_SIZE,
                    color,
                    self.width,
                    rows,
                )
            })
            .find(|galley| galley.rect.height() <= remaining && !galley.is_empty());

        if let Some(detail) = detail {
            let title_position = -(detail.rect.height() + gap) * 0.5;
            let detail_position = (title_height + gap) * 0.5;
            paint_face_text(painter, title, color, self, vec2(0.0, title_position));
            paint_face_text(painter, detail, color, self, vec2(0.0, detail_position));
        } else {
            paint_face_text(painter, title, color, self, Vec2::ZERO);
        }
    }
}

fn page_footer(
    painter: &egui::Painter,
    file: &FileCard,
    color: Color32,
    width: f32,
    height: f32,
) -> Option<Arc<egui::Galley>> {
    if height < 8.5 {
        return None;
    }
    let lines = line_count(file);
    let created = file.created.as_deref().unwrap_or("—");
    let updated = file.updated.as_deref().unwrap_or("—");
    let layout = |text: String, rows| {
        let galley = aligned_face_label(painter, &text, 8.5, color, width, rows, egui::Align::Max);
        (!galley.elided && galley.rect.width() <= width && galley.rect.height() <= height)
            .then_some(galley)
    };
    if created == updated && created != "—" {
        if let Some(compact) = layout(format!("{lines}  C/U{created}"), 1)
            .or_else(|| layout(format!("{lines}\nC/U{created}"), 2))
        {
            return Some(compact);
        }
    }
    layout(format!("{lines}  C{created}  U{updated}"), 1)
        .or_else(|| layout(format!("{lines}  C{created}\nU{updated}"), 2))
        .or_else(|| layout(format!("{lines}\nC{created}\nU{updated}"), 3))
}

fn line_count(file: &FileCard) -> String {
    file.lines
        .map_or_else(|| "—L".into(), |lines| format!("{lines}L"))
}

fn face_label(
    painter: &egui::Painter,
    text: &str,
    size: f32,
    color: Color32,
    width: f32,
    max_rows: usize,
) -> Arc<egui::Galley> {
    aligned_face_label(
        painter,
        text,
        size,
        color,
        width,
        max_rows,
        egui::Align::Center,
    )
}

fn aligned_face_label(
    painter: &egui::Painter,
    text: &str,
    size: f32,
    color: Color32,
    width: f32,
    max_rows: usize,
    align: egui::Align,
) -> Arc<egui::Galley> {
    let mut job =
        egui::text::LayoutJob::simple(text.to_owned(), FontId::proportional(size), color, width);
    job.halign = align;
    job.wrap.max_rows = max_rows;
    painter.layout_job(job)
}

fn paint_face_text(
    painter: &egui::Painter,
    mut galley: Arc<egui::Galley>,
    color: Color32,
    face: &LabelPlane,
    position: Vec2,
) {
    // Preserve the texture atlas coordinates while laying the glyphs on the face.
    let shift = -galley.rect.center().to_vec2();
    let galley_mut = Arc::make_mut(&mut galley);
    galley_mut.mesh_bounds = Rect::NOTHING;
    for placed in &mut galley_mut.rows {
        let offset = placed.pos.to_vec2() + shift;
        placed.pos = Pos2::ZERO;
        let row = Arc::make_mut(&mut placed.row);
        row.visuals.mesh_bounds = Rect::NOTHING;
        for vertex in &mut row.visuals.mesh.vertices {
            let local = vertex.pos.to_vec2() + offset;
            vertex.pos = (face.across * local.x + face.down * local.y).to_pos2();
            row.visuals.mesh_bounds.extend_with(vertex.pos);
        }
        galley_mut.mesh_bounds = galley_mut.mesh_bounds.union(row.visuals.mesh_bounds);
    }
    galley_mut.rect = galley_mut.mesh_bounds;
    painter.galley(
        face.center + face.across * position.x + face.down * position.y,
        galley,
        color,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_depth_increases_with_lines_and_stops_at_the_cap() {
        assert!(file_half_depth(0) < file_half_depth(15));
        assert!(file_half_depth(15) < file_half_depth(500));
        assert!(file_half_depth(500) < file_half_depth(MAX_THICKNESS_LINES));
        assert_eq!(
            file_half_depth(MAX_THICKNESS_LINES),
            file_half_depth(20_000)
        );
    }

    #[test]
    fn box_faces_keep_glyph_dimensions_fixed_as_the_box_grows() {
        let body = Body::solid(Point::new(1.0, 2.0, 3.0), 0.82);
        let plane = |scale| {
            let projection = Projection::new(Camera::default(), Pos2::ZERO, scale, 36.0);
            let shape = BoxShape::new(0, body, &projection);
            assert!(shape.faces[3].visible());
            LabelPlane::new([6, 7, 3, 2].map(|i| shape.corners[i])).unwrap()
        };
        let normal = plane(24.0);
        let zoomed = plane(60.0);
        assert!(zoomed.width > normal.width * 2.0);
        assert!(zoomed.height > normal.height * 2.0);
        let glyph_corner = |plane: LabelPlane| plane.across * 7.0 + plane.down * 10.0;
        assert!((glyph_corner(zoomed) - glyph_corner(normal)).length() < 0.001);
    }

    #[test]
    fn zoom_keeps_the_point_under_the_pointer_fixed() {
        let mut camera = Camera::default();
        let screen = |camera: Camera, point: Vec2| camera.offset + point * camera.zoom;
        let anchor = vec2(125.0, -76.0);
        let point = (anchor - camera.offset) / camera.zoom;
        camera.zoom_at(1.8, anchor);
        assert!((screen(camera, point) - anchor).length() < 0.001);
        camera.zoom_at(120.0, anchor);
        assert!((screen(camera, point) - anchor).length() < 0.001);
        assert_eq!(camera.zoom, 4.0);
        assert!((screen(camera, vec2(9.0, 0.0)) - anchor).length() > 20.0);
    }

    #[test]
    fn orbit_pivots_on_the_pressed_file_face() {
        let body = Body::solid(Point::new(3.0, -2.0, 1.0), 1.0);
        let enclosure = Body::enclosing(&[body]);
        let mut camera = Camera::default();
        camera.zoom_at(1.5, vec2(-20.0, 55.0));
        let project = |camera: Camera| {
            Projection::new(
                camera,
                Pos2::new(180.0, 250.0) + camera.offset,
                50.0 * camera.zoom,
                38.0,
            )
        };
        let before = project(camera);
        let press = before.project(body.center).0 + vec2(5.0, 8.0);
        let pivot = before.orbit_pivot(press, &[enclosure, body]);
        let offset = pivot - body.center;
        assert!(offset.x.abs() <= body.half.x + 0.001);
        assert!(offset.y.abs() <= body.half.y + 0.001);
        assert!(offset.z.abs() <= body.half.z + 0.001);
        let (a, depth_a) = before.project(pivot);
        assert!(a.distance(press) < 0.001);
        camera.orbit(vec2(80.0, -185.0), pivot);
        let after = project(camera);
        let (b, depth_b) = after.project(pivot);
        assert!(b.distance(press) < 0.001);
        assert!((depth_b - depth_a).abs() < 0.001);
        assert!(camera.pitch < 0.0);
        assert!(
            before
                .project(Point::default())
                .0
                .distance(after.project(Point::default()).0)
                > 10.0
        );
    }

    #[test]
    fn orbit_has_symmetric_vertical_limits() {
        let mut camera = Camera::default();
        camera.orbit(vec2(0.0, 900.0), Point::default());
        let upper = camera.pitch;
        camera.orbit(vec2(0.0, -900.0), Point::default());
        assert_eq!(camera.pitch, -upper);
    }

    #[test]
    fn dragging_down_tilts_the_camera_in_the_opposite_direction() {
        let mut camera = Camera::default();
        let before = camera.pitch;
        camera.orbit(vec2(0.0, 12.0), Point::default());
        assert!(camera.pitch > before);
        camera.orbit(vec2(0.0, -24.0), Point::default());
        assert!(camera.pitch < before);
    }
}
