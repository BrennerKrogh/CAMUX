use std::sync::Arc;

use eframe::egui::emath::GuiRounding as _;
use eframe::egui::{self, Color32, FontId, Pos2, Rect, Sense, Shape, Stroke, Vec2, vec2};

use crate::theme::Palette;

mod connections;
mod occlusion;

use super::layout::{self, Point};
use super::links::Note;
use super::project::{ChangedFiles, FileCard, Kind, Node, Project, View};
use super::{Selection, data_objects, external};
use occlusion::Occlusion;

pub(super) struct Scene {
    bodies: Vec<Body>,
    camera: Camera,
    drag_pivot: Option<Point>,
    home: Camera,
    distance: f32,
    floor: f32,
    fit: Rect,
    animation: Option<CameraAnimation>,
    folder_press: Option<(usize, Pos2)>,
}

#[derive(Clone, Copy, PartialEq)]
struct Camera {
    yaw: f32,
    pitch: f32,
    zoom: f32,
    offset: Vec2,
    focus: Point,
}

struct CameraAnimation {
    from: Camera,
    to: Camera,
    start: f64,
}

impl CameraAnimation {
    const DURATION: f64 = 0.36;

    fn at(&self, now: f64) -> (Camera, bool) {
        let t = ((now - self.start) / Self::DURATION).clamp(0.0, 1.0) as f32;
        let mix = t * t * (3.0 - 2.0 * t);
        let lerp = |from, to| from + (to - from) * mix;
        (
            Camera {
                yaw: lerp(self.from.yaw, self.to.yaw),
                pitch: lerp(self.from.pitch, self.to.pitch),
                zoom: lerp(self.from.zoom, self.to.zoom),
                offset: self.from.offset + (self.to.offset - self.from.offset) * mix,
                focus: self.from.focus + (self.to.focus - self.from.focus) * mix,
            },
            t >= 1.0,
        )
    }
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
        let perspective = self.perspective(view.z);
        let screen = self.center + (self.scale * perspective) * vec2(view.x, -view.y);
        (screen, view.z)
    }

    fn perspective(&self, depth: f32) -> f32 {
        self.distance / (self.distance - depth).max(self.distance * 0.05)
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

const NODE_TITLE_SIZE: f32 = 14.0;
const NODE_DETAIL_SIZE: f32 = 9.0;
const DETAIL_ZOOM: f32 = 1.5;
const BOX_HALF: Point = Point::new(1.52, 1.10, 1.04);
const FILE_FACE_SCALE: f32 = 0.96;
const FILE_FACE_ENLARGEMENT: f32 = 1.23;
const FILE_DEPTH_SCALE: f32 = 0.78;
const SERVICE_HALF: Point = Point::new(3.50, 1.64, 0.64);
const ENCLOSURE_PADDING: Point = Point::new(1.15, 1.0, 1.25);
const PAPER_THIN_LINES: usize = 100;
const MAX_THICKNESS_LINES: usize = 1_000;

fn file_half_depth(lines: usize) -> f32 {
    let above_paper = lines
        .min(MAX_THICKNESS_LINES)
        .saturating_sub(PAPER_THIN_LINES);
    let scale = above_paper as f32 / (MAX_THICKNESS_LINES - PAPER_THIN_LINES) as f32;
    0.035 + 1.01 * scale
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
        if matches!(node.kind, Kind::External(_)) {
            return Self {
                center: front,
                half: SERVICE_HALF * size,
                enclosure: false,
            };
        }
        let Some(file) = &node.file else {
            return Self::solid(front, size);
        };
        let half = Point::new(
            1.86 * FILE_FACE_SCALE,
            2.16 * FILE_FACE_SCALE,
            file_half_depth(file.lines.unwrap_or(0)) * FILE_DEPTH_SCALE,
        ) * size;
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
            half: (high - low) * 0.5 + ENCLOSURE_PADDING,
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

const FILE_FRONT: [usize; 4] = [7, 6, 2, 3];
const VERTICAL_FACES: [[usize; 4]; 4] = [[4, 5, 1, 0], [5, 6, 2, 1], FILE_FRONT, [7, 4, 0, 3]];
const FACE_PADDING: Vec2 = vec2(6.0, 4.0);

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
    depths: [f32; 4],
    shade: f32,
}

impl Face {
    fn visible(&self) -> bool {
        let [a, b, _, d] = self.polygon;
        cross(b - a, d - a) < -0.001
    }

    fn depth_at(&self, pos: Pos2) -> f32 {
        // Reciprocal distance from the eye is affine across a projected face.
        let [a, b, _, d] = self.polygon;
        let [za, zb, _, zd] = self.depths;
        let (ab, ad, ap) = (b - a, d - a, pos - a);
        za + ((zb - za) * cross(ap, ad) + (zd - za) * cross(ab, ap)) / cross(ab, ad)
    }
}

struct BoxShape {
    id: usize,
    center: Pos2,
    depth: f32,
    perspective: f32,
    bounds: Rect,
    faces: [Face; 6],
    corners: [Pos2; 8],
    enclosure: bool,
}

impl BoxShape {
    fn new(id: usize, body: Body, projection: &Projection) -> Self {
        let projected = body.corners().map(|point| projection.project(point));
        let corners = projected.map(|(pos, _)| pos);
        let bounds = Rect::from_points(&corners);
        let (center, depth) = projection.project(body.center);
        let faces = SIDES.map(|(ids, shade)| Face {
            polygon: ids.map(|id| corners[id]),
            depths: ids.map(|id| projection.perspective(projected[id].1)),
            shade,
        });
        Self {
            id,
            center,
            depth,
            perspective: projection.perspective(depth),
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

    fn depth_at(&self, pos: Pos2) -> Option<f32> {
        self.bounds.contains(pos).then_some(())?;
        self.faces
            .iter()
            .filter(|face| face.visible())
            .find(|face| {
                (0..4).all(|i| {
                    let start = face.polygon[i];
                    let edge = face.polygon[(i + 1) % 4] - start;
                    cross(edge, pos - start) <= 0.0
                })
            })
            .map(|face| face.depth_at(pos))
    }

    fn port(&self, toward: Pos2) -> (Pos2, f32) {
        let dir = (toward - self.center).normalized();
        let mut distance = 0.0_f32;
        let mut depth = self.perspective;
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
                if (0.0..=1.0).contains(&u) && t > distance {
                    distance = t;
                    depth = face.depth_at(self.center + dir * t);
                }
            }
        }
        (self.center + dir * (distance + 3.0), depth)
    }
}

struct DataTab<'a> {
    body: Body,
    selection: Selection,
    label: &'a str,
}

impl<'a> DataTab<'a> {
    fn for_file(
        file: Body,
        node: usize,
        objects: &'a [crate::inkling::DataObject],
    ) -> impl Iterator<Item = Self> {
        let visible = objects
            .iter()
            .take(data_objects::VISIBLE_TABS)
            .map(|object| object.name.as_str())
            .enumerate()
            .map(|(index, name)| (Some(index), name));
        let overflow = (objects.len() > data_objects::VISIBLE_TABS).then_some((None, "…"));
        visible
            .chain(overflow)
            .enumerate()
            .map(move |(slot, (index, label))| {
                let width = 2.0 * file.half.x;
                let half = Point::new(
                    width * if index.is_some() { 0.115 } else { 0.055 },
                    file.half.y * 0.13,
                    file.half.z.clamp(0.045, 0.12),
                );
                let center = file.center
                    + Point::new(
                        -file.half.x + width * (0.025 + 0.255 * slot as f32) + half.x,
                        -file.half.y - half.y + file.half.y * 0.012,
                        file.half.z - half.z,
                    );
                Self {
                    body: Body {
                        center,
                        half,
                        enclosure: false,
                    },
                    selection: Selection::DataObject(node, index),
                    label,
                }
            })
    }

    fn draw(
        &self,
        painter: &egui::Painter,
        shape: &BoxShape,
        palette: Palette,
        active: bool,
        (projection, home): (&Projection, &Projection),
    ) {
        let border = palette
            .accent
            .lerp_to_gamma(palette.text, if active { 0.40 } else { 0.12 });
        for face in shape.faces.iter().filter(|face| face.visible()) {
            let fill = palette.surface.lerp_to_gamma(
                palette.accent,
                face.shade + if active { 0.23 } else { 0.07 },
            );
            painter.add(Shape::convex_polygon(
                face.polygon.to_vec(),
                fill,
                Stroke::new(if active { 1.5 } else { 1.0 }, border),
            ));
        }
        if shape.faces[3].visible() {
            let front = FILE_FRONT.map(|i| self.body.corners()[i]);
            let live_size = projected_face_size(front.map(|point| projection.project(point).0));
            if live_size.y >= 4.0 && live_size.x >= 8.0 {
                let reference = projected_face_size(front.map(|point| home.project(point).0));
                let size = reference.max(vec2(35.0, 14.0));
                let label = face_label(painter, self.label, 10.0, palette.text, size.x - 4.0, 1);
                FaceText::new(front, size, projection).paint(
                    painter,
                    label,
                    palette.text,
                    size * 0.5,
                );
            }
        }
    }
}

fn cross(a: Vec2, b: Vec2) -> f32 {
    a.x * b.y - a.y * b.x
}

impl Scene {
    pub fn new(view: &View) -> Self {
        Self::from_bodies(layout_bodies(view))
    }

    fn from_bodies(bodies: Vec<Body>) -> Self {
        let solids = || bodies.iter().filter(|body| !body.enclosure);
        let radius = solids()
            .map(|body| body.center.length() + body.half.length())
            .fold(0.0, f32::max);
        let distance = 22.0 + radius * 3.0;
        let floor = solids()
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
            animation: None,
            folder_press: None,
        }
    }

    pub fn refresh_services(&mut self, view: &View) {
        let mut bodies = self.bodies[..view.external_node_start].to_vec();
        layout_services(view, &mut bodies);
        let mut updated = Self::from_bodies(bodies);
        if self.camera != self.home || self.animation.is_some() {
            updated.camera = self.camera;
            updated.drag_pivot = self.drag_pivot;
            updated.animation = self.animation.take();
            updated.folder_press = self.folder_press;
            // Preserve the live projection while the user is inspecting the map.
            updated.fit = self.fit;
            updated.distance = self.distance;
        }
        *self = updated;
    }

    pub fn focus_folder(
        &mut self,
        id: usize,
        rect: Rect,
        cover: Rect,
        now: f64,
        pointer: Option<Pos2>,
    ) {
        let body = self.bodies[id];
        if !body.enclosure {
            return;
        }
        let mut available = rect.shrink(16.0);
        if cover.center().y < rect.center().y {
            available.min.y = cover.bottom() + 10.0;
        } else {
            available.max.y = cover.top() - 10.0;
        }
        if available.width() < 60.0 || available.height() < 50.0 {
            available = rect.shrink(14.0);
        }
        let mut target = Camera {
            yaw: self.camera.yaw
                + (-0.20 - self.camera.yaw + std::f32::consts::PI)
                    .rem_euclid(std::f32::consts::TAU)
                - std::f32::consts::PI,
            pitch: 0.22,
            focus: body.center,
            ..Camera::default()
        };
        let unit = Projection::new(target, Pos2::ZERO, 1.0, self.distance);
        let bounds = BoxShape::new(id, body, &unit).bounds;
        let base = self.projection_for(rect, target).scale;
        let scale = (available.width() / bounds.width()).min(available.height() / bounds.height());
        target.zoom = (scale / base * 0.93).clamp(0.5, 4.0);
        target.offset = available.center() - rect.center()
            + base * target.zoom * (self.fit.center() - bounds.center());
        self.folder_press = pointer.map(|pos| (id, pos));
        self.animation = Some(CameraAnimation {
            from: self.camera,
            to: target,
            start: now,
        });
    }

    fn projection(&self, rect: Rect) -> Projection {
        self.projection_for(rect, self.camera)
    }

    pub fn visible_cards(&self, rect: Rect, viewport: Rect, cover: Option<Rect>) -> Vec<usize> {
        let projection = self.projection(rect);
        let boxes: Vec<_> = self
            .bodies
            .iter()
            .enumerate()
            .filter(|(_, body)| !body.enclosure)
            .map(|(id, &body)| BoxShape::new(id, body, &projection))
            .filter(|shape| shape.bounds.intersects(viewport))
            .collect();
        boxes
            .iter()
            .filter_map(|shape| {
                let bounds = shape.bounds.intersect(viewport);
                if !bounds.is_positive() || cover.is_some_and(|cover| cover.contains_rect(bounds)) {
                    return None;
                }
                shape
                    .faces
                    .iter()
                    .filter(|face| face.visible())
                    .any(|face| {
                        let bounds = Rect::from_points(&face.polygon).intersect(viewport);
                        bounds.is_positive()
                            && Occlusion::new(face, bounds, &boxes, shape.id)
                                .visible_in(face, viewport, cover)
                    })
                    .then_some(shape.id)
            })
            .collect()
    }

    fn projection_for(&self, rect: Rect, camera: Camera) -> Projection {
        let scale = ((rect.width() - 24.0) / self.fit.width())
            .min((rect.height() - 68.0) / self.fit.height())
            .clamp(5.0, 94.0)
            * camera.zoom;
        Projection::new(
            camera,
            rect.center() + camera.offset - scale * self.fit.center().to_vec2(),
            scale,
            self.distance,
        )
    }

    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        project: &Project,
        view: &View,
        selected: Option<Selection>,
        changed_files: &ChangedFiles,
        highlights: Option<&[bool]>,
        notes: &[Note],
        service_note: Option<&Note>,
        rect: Rect,
        cover: Option<Rect>,
    ) -> Option<Interaction> {
        if let Some(animation) = &self.animation {
            let (camera, complete) = animation.at(ui.input(|input| input.time));
            self.camera = camera;
            if complete {
                self.animation = None;
            } else {
                ui.ctx().request_repaint();
            }
        }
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
            self.animation = None;
            self.folder_press = None;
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
                self.animation = None;
                self.folder_press = None;
                self.camera
                    .zoom_at((scroll * 0.003).exp(), pos - rect.center());
            }
        }
        let painter = ui.painter_at(rect);
        let mut dimmed = painter.clone();
        dimmed.multiply_opacity(0.5);
        let changes: Vec<_> = (0..view.nodes.len())
            .map(|id| view.changed(id, changed_files))
            .collect();
        let mut focus = include_changes(Focus::new(view, selected), view, &changes);
        if let Some(highlights) = highlights {
            let focus = focus.get_or_insert_with(|| Focus {
                nodes: vec![false; view.nodes.len()],
                edges: vec![false; view.edges.len()],
                file: false,
            });
            for (visible, &matched) in focus.nodes.iter_mut().zip(highlights) {
                *visible |= matched;
            }
            for (visible, edge) in focus.edges.iter_mut().zip(&view.edges) {
                *visible |= highlights[edge.from] && highlights[edge.to];
            }
        }
        let node_painter = |id| {
            if focus.as_ref().is_none_or(|focus| focus.nodes[id]) {
                &painter
            } else {
                &dimmed
            }
        };
        let mut palette = Palette::for_ui(ui);
        if palette.terminal_tint.is_none() {
            palette.text = Color32::from_gray(if palette.surface.intensity() < 0.5 {
                238
            } else {
                26
            });
            palette.text_secondary = palette.surface.lerp_to_gamma(palette.text, 0.69);
        }
        let show_detail = self.camera.zoom >= DETAIL_ZOOM;
        let projection = self.projection(rect);
        let home_projection = self.projection_for(rect, self.home);
        let floor_painter = if focus.is_some() { &dimmed } else { &painter };
        draw_floor(
            floor_painter,
            &projection,
            palette,
            self.floor,
            &self.bodies,
            node_painter,
        );

        let mut boxes: Vec<_> = self
            .bodies
            .iter()
            .enumerate()
            .map(|(id, &body)| BoxShape::new(id, body, &projection))
            .collect();
        let tabs: Vec<_> = view
            .nodes
            .iter()
            .enumerate()
            .flat_map(|(id, node)| {
                DataTab::for_file(self.bodies[id], id, project.data_objects(node))
            })
            .collect();
        let tab_for = |shape: &BoxShape| {
            shape
                .id
                .checked_sub(view.nodes.len())
                .and_then(|id| tabs.get(id))
        };
        // Keep graph nodes first so edge endpoints can still index them. The
        // tabs also occlude connections and enclosure labels behind them.
        boxes.extend(
            tabs.iter()
                .enumerate()
                .map(|(id, tab)| BoxShape::new(view.nodes.len() + id, tab.body, &projection)),
        );
        let headers: Vec<_> = boxes
            .iter()
            .filter(|shape| shape.enclosure)
            .filter_map(|shape| {
                EnclosureLabel::new(
                    &painter,
                    shape,
                    &view.nodes[shape.id],
                    palette,
                    self.bodies[shape.id],
                    (&projection, &home_projection),
                    &boxes,
                )
            })
            .collect();

        let connections = connections::build(view, &boxes, !show_detail, selected, focus.as_ref());
        let badges = connections::badges(&painter, view, &connections, &boxes, &headers);
        boxes.sort_by(|a, b| a.depth.total_cmp(&b.depth));
        let hovered = hover.and_then(|pos| {
            if let Some(header) = headers.iter().rev().find(|header| header.contains(pos)) {
                return Some(Selection::Node(header.id));
            }
            let card = boxes
                .iter()
                .filter(|shape| !shape.enclosure)
                .filter_map(|shape| Some((shape.depth_at(pos)?, shape)))
                .max_by(|(a, _), (b, _)| a.total_cmp(b))
                .map(|(_, shape)| shape);
            if let Some(tab) = card.and_then(tab_for) {
                return Some(tab.selection);
            }
            let hit_radius = if card.is_some() { 3.0 } else { 7.0 };
            badges
                .iter()
                .find(|badge| badge.rect.contains(pos))
                .map(|badge| Selection::Edge(badge.id))
                .or_else(|| connections::pick(&connections, pos, hit_radius).map(Selection::Edge))
                .or_else(|| card.map(|shape| Selection::Node(shape.id)))
                .or_else(|| {
                    boxes
                        .iter()
                        .rev()
                        .find(|shape| shape.enclosure && shape.outline_contains(pos))
                        .map(|shape| Selection::Node(shape.id))
                })
        });
        let node_active = |node| {
            changes[node]
                || highlights.is_some_and(|matches| matches[node])
                || [selected, hovered]
                    .into_iter()
                    .any(|selection| match selection {
                        Some(Selection::Node(id) | Selection::DataObject(id, _)) => id == node,
                        Some(Selection::Edge(id)) => {
                            let edge = &view.edges[id];
                            edge.from == node || edge.to == node
                        }
                        None => false,
                    })
        };
        for shape in boxes.iter().filter(|shape| !shape.enclosure) {
            if let Some(tab) = tab_for(shape) {
                let node = tab.selection.node().unwrap();
                tab.draw(
                    node_painter(node),
                    shape,
                    palette,
                    [selected, hovered].contains(&Some(tab.selection)),
                    (&projection, &home_projection),
                );
                continue;
            }
            let node = &view.nodes[shape.id];
            let painter = node_painter(shape.id);
            let service = view
                .service(shape.id)
                .map(|service| external::color(service.kind, palette));
            draw_box(
                painter,
                shape,
                node,
                palette,
                node_active(shape.id),
                service,
            );
            let mut text_palette = palette;
            if let Some(color) = service {
                text_palette.text_secondary = palette.text.lerp_to_gamma(color, 0.6);
            }
            draw_box_text(
                painter,
                shape,
                node,
                text_palette,
                self.bodies[shape.id],
                (&projection, &home_projection),
                show_detail,
                project
                    .file_summary(node)
                    .map(|summary| summary.brief.as_str()),
            );
        }

        for shape in boxes.iter().filter(|shape| shape.enclosure) {
            draw_enclosure(
                node_painter(shape.id),
                shape,
                palette,
                node_active(shape.id),
            );
        }
        connections::draw(
            (&painter, &dimmed),
            view,
            connections,
            badges,
            notes,
            palette,
            (selected, hovered),
            focus.as_ref(),
        );
        // What a selected outside service is used for, under its box.
        if let Some(Selection::Node(id)) = selected
            && service_note.is_some()
            && let Some(shape) = boxes.iter().find(|shape| shape.id == id)
        {
            connections::note(&painter, shape.bounds, service_note, palette, true);
        }

        for header in headers {
            let painter = node_painter(header.id);
            header.draw(painter, palette);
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
        if let Some(Selection::Edge(id)) = hovered
            && self.drag_pivot.is_none()
        {
            response.clone().on_hover_ui_at_pointer(|ui| {
                connections::tooltip(ui, project, view, id, palette);
            });
        }
        if let Some(Selection::DataObject(id, index)) = hovered
            && self.drag_pivot.is_none()
        {
            let objects = project.data_objects(&view.nodes[id]);
            let tip = index.and_then(|index| objects.get(index)).map_or_else(
                || {
                    format!(
                        "{} more data objects",
                        objects.len() - data_objects::VISIBLE_TABS
                    )
                },
                |object| object.name.clone(),
            );
            response.clone().on_hover_text(tip);
        }
        if response.clicked() {
            let pointer = hover?;
            let open = response.double_clicked() || response.triple_clicked();
            let repeated_folder = self.folder_press.filter(|&(id, pos)| {
                open && selected == Some(Selection::Node(id)) && pointer.distance(pos) <= 8.0
            });
            if let Some(selection) = repeated_folder
                .map(|(id, _)| Selection::Node(id))
                .or(hovered)
            {
                Some(Interaction::Select {
                    selection,
                    open,
                    pointer,
                })
            } else {
                self.animation = None;
                self.folder_press = None;
                Some(Interaction::Deselect)
            }
        } else {
            None
        }
    }
}

struct Focus {
    nodes: Vec<bool>,
    edges: Vec<bool>,
    file: bool,
}

fn include_changes(focus: Option<Focus>, view: &View, changes: &[bool]) -> Option<Focus> {
    if !changes.iter().any(|&changed| changed) {
        return focus;
    }
    let mut focus = focus.unwrap_or_else(|| Focus {
        nodes: vec![false; view.nodes.len()],
        edges: vec![false; view.edges.len()],
        file: false,
    });
    for (node, &changed) in focus.nodes.iter_mut().zip(changes) {
        *node |= changed;
    }
    for (visible, edge) in focus.edges.iter_mut().zip(&view.edges) {
        *visible |= changes[edge.from] && changes[edge.to];
    }
    Some(focus)
}

impl Focus {
    fn new(view: &View, selected: Option<Selection>) -> Option<Self> {
        let id = selected.and_then(Selection::node)?;
        let selected = &view.nodes[id];
        let mut nodes = vec![false; view.nodes.len()];
        let mut edges = vec![false; view.edges.len()];
        nodes[id] = true;
        let file = !matches!(selected.kind, Kind::Folder);
        if file {
            for (index, (visible, edge)) in edges.iter_mut().zip(&view.edges).enumerate() {
                if !view.is_bundle(index) && (edge.from == id || edge.to == id) {
                    nodes[edge.from] = true;
                    nodes[edge.to] = true;
                    *visible = true;
                }
            }
        } else {
            nodes[selected.children.clone()].fill(true);
            for (index, (visible, edge)) in edges.iter_mut().zip(&view.edges).enumerate() {
                if index >= view.external_edge_start && nodes[edge.from] {
                    nodes[edge.to] = true;
                }
                *visible = nodes[edge.from] && nodes[edge.to];
            }
        }
        Some(Self { nodes, edges, file })
    }
}

pub(super) enum Interaction {
    Select {
        selection: Selection,
        open: bool,
        pointer: Pos2,
    },
    Deselect,
}

fn layout_bodies(view: &View) -> Vec<Body> {
    let mut bodies: Vec<_> = view.nodes[..view.external_node_start]
        .iter()
        .map(|node| Body::for_node(Point::default(), 1.0, node))
        .collect();
    let mut indices = vec![None; view.nodes.len()];
    let mut primary = Vec::new();
    for (id, node) in view.nodes[..view.external_node_start].iter().enumerate() {
        if node.children.is_empty() {
            indices[id] = Some(primary.len());
            primary.push(id);
        }
    }

    let radii: Vec<_> = primary.iter().map(|&id| bodies[id].half.length()).collect();
    let edges = view.edges[..view.bundle_start]
        .iter()
        .filter_map(|edge| Some((indices[edge.from]?, indices[edge.to]?, edge.count())));
    let parents: Vec<_> = primary.iter().map(|&id| view.nodes[id].parent).collect();
    let centers = layout::grouped_positions(&radii, &parents, edges);
    for (id, center) in primary.into_iter().zip(centers) {
        bodies[id].center = bodies[id].center + center;
        // Larger file faces should not move the layout's depth coordinates.
        if matches!(view.nodes[id].kind, Kind::File(_)) {
            bodies[id].half.x *= FILE_FACE_ENLARGEMENT;
            bodies[id].half.y *= FILE_FACE_ENLARGEMENT;
        }
    }

    // Enclosures follow the solved positions and do not affect camera fit.
    for (id, node) in view.nodes[..view.external_node_start].iter().enumerate() {
        if !node.children.is_empty() {
            bodies[id] = Body::enclosing(&bodies[node.children.clone()]);
        }
    }
    layout_services(view, &mut bodies);
    bodies
}

fn layout_services(view: &View, bodies: &mut Vec<Body>) {
    let ground = bodies
        .iter()
        .filter(|body| !body.enclosure)
        .map(|body| body.center.y - body.half.y)
        .fold(0.0_f32, f32::min);
    for id in view.external_node_start..view.nodes.len() {
        let service = view.service(id).unwrap();
        let mut sum = Point::default();
        let mut weight = 0.0;
        for edge in view.edges[view.external_edge_start..]
            .iter()
            .filter(|edge| edge.to == id)
        {
            let count = edge
                .references
                .chunk_by(|a, b| a.source == b.source)
                .count() as f32;
            sum = sum + bodies[edge.from].center * count;
            weight += count;
        }
        let average = sum * weight.max(1.0).recip();
        let y = ground - 4.0 - (service.files as f32).ln_1p() * 2.7;
        let mut body = Body::for_node(Point::new(average.x, y, average.z), 1.0, &view.nodes[id]);
        let clear = |candidate: Point| {
            bodies[view.external_node_start..].iter().all(|other| {
                let offset = other.center - candidate;
                let clearance = other.half + body.half + Point::new(1.4, 1.0, 1.2);
                offset.x.abs() >= clearance.x
                    || offset.y.abs() >= clearance.y
                    || offset.z.abs() >= clearance.z
            })
        };
        // Prefer the consumers' horizontal position, then walk a small grid
        // around that position when multiple foundations share the same spot.
        if !clear(body.center) {
            let center = body.center;
            'search: for radius in 1_i32.. {
                for (x, z) in [
                    (radius, 0),
                    (-radius, 0),
                    (0, radius),
                    (0, -radius),
                    (radius, radius),
                    (-radius, -radius),
                ] {
                    let candidate = center
                        + Point::new(x as f32 * (SERVICE_HALF.x * 2.0 + 1.5), 0.0, z as f32 * 4.4);
                    if clear(candidate) {
                        body.center = candidate;
                        break 'search;
                    }
                }
            }
        }
        bodies.push(body);
    }
}

fn initial_view(bodies: &[Body], distance: f32) -> (Camera, Rect) {
    let default = Camera::default();
    let mut best = (default, Rect::from_center_size(Pos2::ZERO, vec2(3.5, 2.5)));
    let mut best_score = f32::NEG_INFINITY;

    // Score the fitted view in the same proportions as the opening sidebar.
    const SIDEBAR_ASPECT: f32 = 0.9;
    for pitch in [default.pitch, 0.41, 0.74, 0.90] {
        // Start on the side of the scene where the fixed file fronts are visible.
        for yaw in [default.yaw, -0.65, -0.12, 0.14, 0.40, 0.65] {
            let camera = Camera {
                yaw,
                pitch,
                ..default
            };
            let projection = Projection::new(camera, Pos2::ZERO, 1.0, distance);
            let bounds: Vec<_> = bodies
                .iter()
                .enumerate()
                .filter(|(_, body)| !body.enclosure)
                .map(|(id, &body)| BoxShape::new(id, body, &projection).bounds)
                .collect();
            let Some(total) = bounds.iter().copied().reduce(|a, b| a.union(b)) else {
                continue;
            };
            let mut separation = 10.0_f32;
            for (index, a) in bounds.iter().enumerate() {
                for b in &bounds[index + 1..] {
                    let delta = (a.center() - b.center()).abs();
                    let gap = delta - (a.size() + b.size()) * 0.5;
                    separation = separation.min(gap.x.max(gap.y));
                }
            }
            let width = total.width();
            let height = total.height() * SIDEBAR_ASPECT;
            let scale = width.max(height).recip();
            let coverage = width.min(height) * scale;
            let score = separation * scale + coverage * 0.30
                - (pitch - default.pitch).abs() * 0.045
                - yaw.abs() * 0.08;
            if score > best_score {
                best_score = score;
                best = (camera, total);
            }
        }
    }
    best
}

fn draw_floor<'a>(
    painter: &egui::Painter,
    projection: &Projection,
    palette: Palette,
    floor: f32,
    bodies: &[Body],
    node_painter: impl Fn(usize) -> &'a egui::Painter,
) {
    let extent = bodies
        .iter()
        .map(|body| body.center.x.abs().max(body.center.z.abs()) + body.half.x.max(body.half.z))
        .fold(4.0, f32::max)
        + 3.0;
    let limit = (extent / 2.0).ceil() as i32;
    let stroke = Stroke::new(1.0, palette.plane.lerp_to_gamma(palette.grid, 0.38));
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
    for (id, body) in bodies
        .iter()
        .enumerate()
        .filter(|(_, body)| !body.enclosure)
    {
        let point = body.center;
        let foot = projection.project(Point::new(point.x, floor, point.z)).0;
        let base = projection
            .project(point + Point::new(0.0, -body.half.y, 0.0))
            .0;
        let color = palette.plane.lerp_to_gamma(palette.text, 0.12);
        let painter = node_painter(id);
        painter.line_segment([foot, base], Stroke::new(1.0, color));
        painter.circle_filled(foot, 1.7, color);
    }
}

fn segment_distance(pos: Pos2, start: Pos2, end: Pos2) -> f32 {
    let segment = end - start;
    let along = ((pos - start).dot(segment) / segment.length_sq().max(0.001)).clamp(0.0, 1.0);
    pos.distance(start + segment * along)
}

fn draw_enclosure(painter: &egui::Painter, shape: &BoxShape, palette: Palette, active: bool) {
    let color = if active {
        palette.accent
    } else {
        palette.plane.lerp_to_gamma(palette.text, 0.26)
    };
    let radius = if active { 1.55 } else { 1.1 };
    for (a, b) in BOX_EDGES {
        if SIDES.iter().zip(&shape.faces).any(|((corners, _), face)| {
            corners.contains(&a) && corners.contains(&b) && face.visible()
        }) {
            painter.extend(Shape::dotted_line(
                &[shape.corners[a], shape.corners[b]],
                color,
                5.5,
                radius,
            ));
        }
    }
}

struct EnclosureLabel<'a> {
    id: usize,
    rect: Rect,
    title_area: [Pos2; 4],
    detail_area: Option<[Pos2; 4]>,
    face: FaceText<'a>,
    title: Arc<egui::Galley>,
    detail: Option<FittedText>,
    occlusion: Occlusion,
}

impl<'a> EnclosureLabel<'a> {
    const MARGIN: Vec2 = vec2(7.0, 6.0);
    const GAP: f32 = 2.0;

    fn new(
        painter: &egui::Painter,
        shape: &BoxShape,
        node: &Node,
        palette: Palette,
        body: Body,
        (projection, home): (&'a Projection, &Projection),
        boxes: &[BoxShape],
    ) -> Option<Self> {
        if !shape.faces[3].visible() || !shape.bounds.intersects(painter.clip_rect()) {
            return None;
        }
        let corners = body.corners();
        let front = FILE_FRONT.map(|i| corners[i]);
        // The fixed layout is measured in the home view, just like a file card.
        let size =
            projected_face_size(front.map(|point| home.project(point).0)).max(vec2(70.0, 48.0));
        let face = FaceText::new(front, size, projection);
        let available = size - 2.0 * Self::MARGIN;
        let width = available.x.min(146.0);
        let title = section_title(painter, node, palette.text, width, egui::Align::Min);
        let detail = fit_subtext(
            painter,
            description(node),
            palette.text_secondary,
            width,
            (available.y - title.size().y - Self::GAP).min(27.0),
            egui::Align::Min,
        );
        // Hit-test the text bands so the vacant part of a transparent label
        // doesn't intercept clicks on files and arrows behind it.
        let text_area = |start: Vec2, size: Vec2| {
            let margin = vec2(1.0, 1.0);
            let low = start - margin;
            let high = start + size + margin;
            [low, vec2(high.x, low.y), high, vec2(low.x, high.y)].map(|point| face.project(point))
        };
        let title_area = text_area(Self::MARGIN, title.size());
        let detail_area = detail.as_ref().map(|detail| {
            text_area(
                Self::MARGIN + vec2(0.0, title.size().y + Self::GAP),
                detail.size(),
            )
        });
        let title_rect = Rect::from_points(&title_area);
        let rect = detail_area
            .as_ref()
            .map_or(title_rect, |area| title_rect.union(Rect::from_points(area)));
        Some(Self {
            id: shape.id,
            rect,
            title_area,
            detail_area,
            face,
            title,
            detail,
            occlusion: Occlusion::new(&shape.faces[3], rect.expand(1.0), boxes, shape.id),
        })
    }

    fn contains(&self, pos: Pos2) -> bool {
        let contains = |area: &[Pos2; 4]| {
            area.iter()
                .enumerate()
                .all(|(i, &a)| cross(area[(i + 1) % 4] - a, pos - a) >= 0.0)
        };
        self.rect.contains(pos)
            && !self.occlusion.contains(pos)
            && (contains(&self.title_area) || self.detail_area.as_ref().is_some_and(contains))
    }

    fn draw(self, painter: &egui::Painter, palette: Palette) {
        let title_size = self.title.size();
        self.face.paint_clipped(
            painter,
            self.title,
            palette.text,
            Self::MARGIN + title_size * 0.5,
            1.0,
            Some(&self.occlusion),
        );
        if let Some(detail) = self.detail {
            let position = Self::MARGIN + vec2(0.0, title_size.y + Self::GAP) + detail.size() * 0.5;
            self.face.paint_clipped(
                painter,
                detail.galley,
                palette.text_secondary,
                position,
                detail.scale,
                Some(&self.occlusion),
            );
        }
    }
}

fn draw_box(
    painter: &egui::Painter,
    shape: &BoxShape,
    node: &Node,
    palette: Palette,
    active: bool,
    service: Option<Color32>,
) {
    let tint = match node.kind {
        Kind::File(_) => palette.baseline,
        Kind::Folder => palette.accent,
        Kind::External(_) => service.unwrap_or(palette.baseline),
    };
    let outline = Stroke::new(
        if active {
            1.9
        } else if service.is_some() {
            1.45
        } else {
            1.0
        },
        service.unwrap_or(if active {
            palette.accent
        } else {
            palette.baseline
        }),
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
        } + if active {
            0.12
        } else if service.is_some() {
            0.10
        } else {
            0.0
        };
        painter.add(Shape::convex_polygon(
            face.polygon.to_vec(),
            palette.surface.lerp_to_gamma(tint, tone),
            outline,
        ));
    }
}

fn draw_box_text(
    painter: &egui::Painter,
    shape: &BoxShape,
    node: &Node,
    palette: Palette,
    body: Body,
    (projection, home): (&Projection, &Projection),
    show_detail: bool,
    generated: Option<&str>,
) {
    let corners = body.corners();
    let reference = projected_face_size(FILE_FRONT.map(|i| home.project(corners[i]).0));
    if let Some(file) = &node.file {
        if shape.faces[3].visible() {
            let page = FilePageText::layout(
                painter,
                node,
                file,
                palette,
                reference,
                show_detail,
                generated,
            );
            let front = FaceText::new(FILE_FRONT.map(|i| corners[i]), page.size, projection);
            page.draw(painter, palette, &front);
        }
        if show_detail && file.lines.is_some_and(|lines| lines > MAX_THICKNESS_LINES) {
            for i in [1, 3] {
                if shape.faces[i + 1].visible() {
                    let size = vec2(28.0, 54.0);
                    let side =
                        FaceText::new(VERTICAL_FACES[i].map(|id| corners[id]), size, projection);
                    let marker = face_label(painter, "…", 9.0, palette.text, size.x, 1);
                    side.paint(painter, marker, palette.text, size * 0.5);
                }
            }
        }
        return;
    }

    // A folder can be read from any vertical side. Its label keeps the same
    // layout when the visible side switches.
    let front = VERTICAL_FACES
        .into_iter()
        .enumerate()
        .filter(|(i, _)| shape.faces[i + 1].visible())
        .max_by(|(_, a), (_, b)| {
            let area = |ids: [usize; 4]| {
                let [a, b, c, d] = ids.map(|id| shape.corners[id]);
                cross(b - a, c - a).abs() + cross(c - a, d - a).abs()
            };
            area(*a).total_cmp(&area(*b))
        });
    if let Some((_, face)) = front {
        let size = reference.max(vec2(54.0, 42.0));
        let face = FaceText::new(face.map(|i| corners[i]), size, projection);
        draw_folder_text(painter, node, palette, &face);
    }
}

fn description(node: &Node) -> &str {
    if node.summary.is_empty() {
        &node.fallback
    } else {
        &node.summary
    }
}

fn projected_face_size([tl, tr, br, bl]: [Pos2; 4]) -> Vec2 {
    vec2(
        tl.distance(tr).min(bl.distance(br)),
        tl.distance(bl).min(tr.distance(br)),
    )
}

struct FaceText<'a> {
    top_left: Point,
    across: Point,
    down: Point,
    size: Vec2,
    projection: &'a Projection,
}

impl<'a> FaceText<'a> {
    fn new([tl, tr, br, bl]: [Point; 4], size: Vec2, projection: &'a Projection) -> Self {
        let (left, right, bottom) = if projection.project(tl).0.x <= projection.project(tr).0.x {
            (tl, tr, bl)
        } else {
            (tr, tl, br)
        };
        Self {
            top_left: left,
            across: right - left,
            down: bottom - left,
            size,
            projection,
        }
    }

    fn project(&self, pos: Vec2) -> Pos2 {
        let uv = pos / self.size;
        self.projection
            .project(self.top_left + self.across * uv.x + self.down * uv.y)
            .0
    }

    fn paint(
        &self,
        painter: &egui::Painter,
        galley: Arc<egui::Galley>,
        color: Color32,
        center: Vec2,
    ) {
        self.paint_scaled(painter, galley, color, center, 1.0);
    }

    fn paint_scaled(
        &self,
        painter: &egui::Painter,
        galley: Arc<egui::Galley>,
        color: Color32,
        center: Vec2,
        scale: f32,
    ) {
        self.paint_clipped(painter, galley, color, center, scale, None);
    }

    fn paint_clipped(
        &self,
        painter: &egui::Painter,
        mut galley: Arc<egui::Galley>,
        color: Color32,
        center: Vec2,
        scale: f32,
        occlusion: Option<&Occlusion>,
    ) {
        // Project glyph vertices from the same plane as the box's geometry.
        // The font atlas and the text layout remain in face-local coordinates.
        let origin = self.project(center);
        let screen_origin = if occlusion.is_some()
            && painter
                .ctx()
                .tessellation_options(|options| options.round_text_to_pixels)
        {
            origin.round_to_pixels(painter.pixels_per_point())
        } else {
            origin
        }
        .to_vec2();
        let shift = center - scale * galley.rect.center().to_vec2();
        let galley_mut = Arc::make_mut(&mut galley);
        galley_mut.mesh_bounds = Rect::NOTHING;
        galley_mut.num_vertices = 0;
        galley_mut.num_indices = 0;
        for placed in &mut galley_mut.rows {
            let offset = scale * placed.pos.to_vec2() + shift;
            placed.pos = Pos2::ZERO;
            let row = Arc::make_mut(&mut placed.row);
            row.visuals.mesh_bounds = Rect::NOTHING;
            for vertex in &mut row.visuals.mesh.vertices {
                vertex.pos =
                    (self.project(scale * vertex.pos.to_vec2() + offset) - origin).to_pos2();
                row.visuals.mesh_bounds.extend_with(vertex.pos);
            }
            if let Some(occlusion) = occlusion
                .filter(|mask| mask.intersects(row.visuals.mesh_bounds.translate(screen_origin)))
            {
                // Preserve color glyphs before clipping changes their original
                // vertex numbers, which egui uses to find their colors.
                if row.glyphs.iter().any(|glyph| glyph.is_color) {
                    for i in row.visuals.glyph_vertex_range.clone() {
                        let glyph = row
                            .glyphs
                            .partition_point(|glyph| glyph.first_vertex as usize <= i);
                        if glyph
                            .checked_sub(1)
                            .and_then(|i| row.glyphs.get(i))
                            .is_some_and(|glyph| glyph.is_color && !glyph.uv_rect.is_nothing())
                        {
                            let vertex = &mut row.visuals.mesh.vertices[i];
                            vertex.color = Color32::from_white_alpha(vertex.color.a());
                        }
                    }
                }
                let mesh = &mut row.visuals.mesh;
                (mesh.vertices, mesh.indices) =
                    occlusion.clip(&mesh.vertices, &mesh.indices, screen_origin);
                row.visuals.mesh_bounds = mesh.calc_bounds();
                row.visuals.glyph_vertex_range = 0..0;
            }
            galley_mut.num_vertices += row.visuals.mesh.vertices.len();
            galley_mut.num_indices += row.visuals.mesh.indices.len();
            galley_mut.mesh_bounds = galley_mut.mesh_bounds.union(row.visuals.mesh_bounds);
        }
        galley_mut.rect = galley_mut.mesh_bounds;
        if galley_mut.num_indices != 0 {
            painter.galley(origin, galley, color);
        }
    }
}

fn draw_folder_text(painter: &egui::Painter, node: &Node, palette: Palette, face: &FaceText<'_>) {
    let width = face.size.x - FACE_PADDING.x;
    let height = face.size.y - FACE_PADDING.y;
    let title = if matches!(node.kind, Kind::External(_)) {
        fit_text(
            painter,
            &node.scope.name,
            palette.text,
            vec2(width, height * 0.66),
            NODE_TITLE_SIZE,
            egui::Align::Center,
        )
    } else {
        FittedText {
            galley: section_title(painter, node, palette.text, width, egui::Align::Center),
            scale: 1.0,
        }
    };
    let gap = 2.0;
    let detail = fit_subtext(
        painter,
        description(node),
        palette.text_secondary,
        width,
        height - title.size().y - gap,
        egui::Align::Center,
    );
    let center = face.size * 0.5;
    if let Some(detail) = detail {
        let title_center = center - vec2(0.0, (detail.size().y + gap) * 0.5);
        let detail_center = center + vec2(0.0, (title.size().y + gap) * 0.5);
        face.paint_scaled(
            painter,
            title.galley,
            palette.text,
            title_center,
            title.scale,
        );
        face.paint_scaled(
            painter,
            detail.galley,
            palette.text_secondary,
            detail_center,
            detail.scale,
        );
    } else {
        face.paint_scaled(painter, title.galley, palette.text, center, title.scale);
    }
}

fn section_title(
    painter: &egui::Painter,
    node: &Node,
    color: Color32,
    width: f32,
    align: egui::Align,
) -> Arc<egui::Galley> {
    let mut job = egui::text::LayoutJob::simple(
        node.scope.name.clone(),
        FontId::proportional(NODE_TITLE_SIZE),
        color,
        width,
    );
    job.halign = align;
    job.wrap.max_rows = 1;
    if node.kind == Kind::Folder {
        job.sections[0].format.underline = Stroke::new(0.8, color);
    }
    painter.layout_job(job)
}

struct FilePageText {
    size: Vec2,
    title: FittedText,
    body: Option<FittedText>,
    footer: Option<FittedText>,
}

impl FilePageText {
    const GAP: f32 = 2.0;

    fn layout(
        painter: &egui::Painter,
        node: &Node,
        file: &FileCard,
        palette: Palette,
        reference: Vec2,
        show_detail: bool,
        generated: Option<&str>,
    ) -> Self {
        // Lay out the file using its home view. The live camera projects this
        // layout as a whole, so line breaks and metadata never change in flight.
        let content = (reference - FACE_PADDING).max(vec2(52.0, 57.0));
        let [width, height] = [content.x, content.y];
        let title = fit_text(
            painter,
            &node.scope.name,
            palette.text,
            vec2(width, (height * 0.42).min(36.0)),
            NODE_TITLE_SIZE,
            egui::Align::Min,
        );
        let size = content + FACE_PADDING;
        if !show_detail {
            return Self {
                size,
                title,
                body: None,
                footer: None,
            };
        }
        let remaining = height - title.size().y - Self::GAP;
        let text = generated.unwrap_or_else(|| {
            if node.summary.is_empty() {
                &file.preview
            } else {
                &node.summary
            }
        });
        let reserve = if text.is_empty() {
            0.0
        } else {
            remaining * 0.42 + Self::GAP
        };
        let footer_height = remaining - reserve;
        let footer = page_footer(painter, file, palette.text_secondary, width, footer_height)
            .or_else(|| page_footer(painter, file, palette.text_secondary, width, remaining))
            .map(|galley| FittedText {
                scale: (footer_height / galley.size().y).min(1.0),
                galley,
            });
        let body_height = remaining
            - footer
                .as_ref()
                .map_or(0.0, |footer| footer.size().y + Self::GAP);
        let body = fit_subtext(
            painter,
            text,
            palette.text_secondary,
            width,
            body_height,
            egui::Align::Min,
        );
        Self {
            size,
            title,
            body,
            footer,
        }
    }

    fn draw(self, painter: &egui::Painter, palette: Palette, face: &FaceText<'_>) {
        let top_left = FACE_PADDING * 0.5;
        let bottom_right = self.size - top_left;
        let title_size = self.title.size();
        face.paint_scaled(
            painter,
            self.title.galley,
            palette.text,
            top_left + title_size * 0.5,
            self.title.scale,
        );
        if let Some(body) = self.body {
            let position = top_left + vec2(0.0, title_size.y + Self::GAP) + body.size() * 0.5;
            face.paint_scaled(
                painter,
                body.galley,
                palette.text_secondary,
                position,
                body.scale,
            );
        }
        if let Some(footer) = self.footer {
            let position = bottom_right - footer.size() * 0.5;
            face.paint_scaled(
                painter,
                footer.galley,
                palette.text_secondary,
                position,
                footer.scale,
            );
        }
    }
}

struct FittedText {
    galley: Arc<egui::Galley>,
    scale: f32,
}

impl FittedText {
    fn size(&self) -> Vec2 {
        self.galley.size() * self.scale
    }
}

fn fit_subtext(
    painter: &egui::Painter,
    text: &str,
    color: Color32,
    width: f32,
    height: f32,
    align: egui::Align,
) -> Option<FittedText> {
    if text.trim().is_empty() || width <= 0.0 || height <= 0.0 {
        return None;
    }
    Some(fit_text(
        painter,
        text,
        color,
        vec2(width, height),
        NODE_DETAIL_SIZE,
        align,
    ))
}

fn fit_text(
    painter: &egui::Painter,
    text: &str,
    color: Color32,
    bounds: Vec2,
    font_size: f32,
    align: egui::Align,
) -> FittedText {
    // Fit the complete text in face coordinates. The camera only projects this
    // layout, so orbit and zoom preserve line breaks and relative text size.
    let fit = |wrap| {
        let galley = aligned_face_label(painter, text, font_size, color, wrap, usize::MAX, align);
        let size = galley.size();
        let scale = (bounds.x / size.x).min(bounds.y / size.y).min(1.0);
        FittedText { galley, scale }
    };
    let mut best = fit(bounds.x);
    let mut upper = 1.0;
    // A smaller scale can fit more text on each line. Refine the largest
    // scale that still fits the width and height together.
    for _ in 0..6 {
        if upper - best.scale <= 0.01 {
            break;
        }
        let scale = (best.scale + upper) * 0.5;
        let alternative = fit(bounds.x / scale);
        if alternative.scale < scale {
            upper = scale;
        }
        if alternative.scale > best.scale {
            best = alternative;
        }
    }
    best
}

fn page_footer(
    painter: &egui::Painter,
    file: &FileCard,
    color: Color32,
    width: f32,
    height: f32,
) -> Option<Arc<egui::Galley>> {
    const FOOTER_SIZE: f32 = 8.0;
    if height < FOOTER_SIZE {
        return None;
    }
    let lines = line_count(file);
    let created = file.created.as_deref().unwrap_or("—");
    let updated = file.updated.as_deref().unwrap_or("—");
    let layout = |text: String, rows| {
        let galley = aligned_face_label(
            painter,
            &text,
            FOOTER_SIZE,
            color,
            width,
            rows,
            egui::Align::Max,
        );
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_data_tabs_open_details_and_list_overflow() {
        use crate::code_map::LoadedMap;
        use crate::inkling::{DataObject, FileSummary};
        use egui_kittest::{Harness, kittest::Queryable as _};

        let root = std::env::temp_dir().join(format!("camux-data-tabs-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("layout.js"), "const users = new Map();").unwrap();
        let mut project = Project::scan(&root, false).unwrap();
        let objects = ["users", "roles", "teams", "groups"]
            .into_iter()
            .enumerate()
            .map(|(index, name)| DataObject {
                name: name.into(),
                description: format!("Holds the {name} records."),
                line: index + 1,
                evidence: String::new(),
            })
            .collect::<Vec<_>>();
        project.apply_summary(
            0,
            Some(FileSummary {
                brief: "Manages local records".into(),
                detail: "Stores local records.".into(),
                services: Some(Vec::new()),
                data_objects: Some(objects.clone()),
            }),
            None,
        );
        let map = LoadedMap::new(project);
        let file = map.scene.bodies[0];
        let tabs = DataTab::for_file(file, 0, &objects).collect::<Vec<_>>();
        assert_eq!(
            tabs.iter().map(|tab| tab.label).collect::<Vec<_>>(),
            ["users", "roles", "teams", "…"]
        );
        assert!(
            tabs.windows(2)
                .all(|pair| pair[0].body.center.x + pair[0].body.half.x
                    < pair[1].body.center.x - pair[1].body.half.x)
        );
        assert!(
            tabs.iter()
                .all(|tab| tab.body.center.y < file.center.y - file.half.y)
        );

        let mut harness = Harness::builder()
            .with_size(vec2(500.0, 600.0))
            .with_context_setup(crate::fonts::install)
            .build_ui_state(
                |ui, map| {
                    map.ui(ui);
                },
                map,
            );
        let tap_tab = |harness: &mut Harness<'_, LoadedMap>, label: &str| {
            let position = harness
                .output()
                .shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    Shape::Text(text) if text.galley.text() == label => {
                        Some(text.pos + text.galley.mesh_bounds.center().to_vec2())
                    }
                    _ => None,
                })
                .unwrap();
            harness.event(egui::Event::PointerMoved(position));
            for pressed in [true, false] {
                harness.event(egui::Event::PointerButton {
                    pos: position,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                });
            }
            harness.run();
        };
        let camera = harness.state().scene.camera;
        tap_tab(&mut harness, "users");
        harness.get_by_label("Holds the users records.");
        harness.get_by_label("layout.js:1");
        assert!(harness.state().scene.camera == camera);
        harness.get_by_label("Close details").click();
        harness.run();
        tap_tab(&mut harness, "…");
        harness.get_by_label("More data objects");
        harness.get_by_label("groups").click();
        harness.run();
        harness.get_by_label("Holds the groups records.");
        harness.get_by_label("layout.js:4");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn viewport_search_excludes_hidden_offscreen_and_covered_cards() {
        let foreground = Body::solid(Point::new(0.0, 0.0, 6.0), 1.0);
        let hidden = Body::solid(Point::default(), 0.5);
        let offscreen = Body::solid(Point::new(14.0, 0.0, 0.0), 1.0);
        let mut scene = Scene::from_bodies(vec![foreground, hidden, offscreen]);
        scene.camera = Camera {
            yaw: 0.0,
            pitch: 0.0,
            ..Camera::default()
        };
        let canvas = Rect::from_min_size(Pos2::ZERO, vec2(600.0, 600.0));
        let center = scene.projection(canvas).project(foreground.center).0;
        let viewport = Rect::from_center_size(center, vec2(140.0, 140.0));
        assert_eq!(scene.visible_cards(canvas, viewport, None), [0]);
        assert!(
            scene
                .visible_cards(canvas, viewport, Some(viewport))
                .is_empty()
        );
    }

    #[test]
    fn widely_used_external_services_sit_farther_below_the_file_layout() {
        let root = std::env::temp_dir().join(format!("camux-foundations-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("one.rs"),
            "let child = Command::new(\"gh\");\nlet db = PgPool::connect(&url);",
        )
        .unwrap();
        std::fs::write(root.join("two.rs"), "let child = Command::new(\"gh\");").unwrap();
        let view = Project::scan(&root, false).unwrap().overview();
        let bodies = layout_bodies(&view);
        let github = view.service_node("github").unwrap();
        let postgres = view.service_node("postgresql").unwrap();
        assert_eq!(view.service(github).unwrap().files, 2);
        assert!(bodies[github].center.y < bodies[postgres].center.y);
        let lowest_file = bodies[..view.external_node_start]
            .iter()
            .map(|body| body.center.y - body.half.y)
            .fold(0.0_f32, f32::min);
        assert!(bodies[postgres].center.y + bodies[postgres].half.y < lowest_file);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn folder_focus_is_local_and_file_focus_follows_direct_imports_in_both_directions() {
        let root = std::env::temp_dir().join(format!("camux-map-focus-{}", std::process::id()));
        for folder in ["first", "second"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        for (name, source) in [
            (
                "first/main.ts",
                "import './local';\nimport '../second/next';",
            ),
            ("first/local.ts", "import '../second/next';"),
            ("first/spare.ts", "export {};"),
            ("second/next.ts", "import './indirect';"),
            ("second/indirect.ts", "export {};"),
            ("second/caller.ts", "import '../first/main';"),
        ] {
            std::fs::write(root.join(name), source).unwrap();
        }
        let view = Project::scan(&root, false).unwrap().overview();
        let node = |name| {
            view.nodes
                .iter()
                .position(|node| node.scope.directory == std::path::Path::new(name))
                .unwrap()
        };
        let edge = |from, to| {
            view.edges
                .iter()
                .position(|edge| (edge.from, edge.to) == (node(from), node(to)))
                .unwrap()
        };

        let folder = Focus::new(&view, Some(Selection::Node(node("first")))).unwrap();
        assert!(folder.nodes[node("first")]);
        assert!(folder.nodes[node("first/spare.ts")]);
        assert!(!folder.nodes[node("second/next.ts")]);
        assert!(folder.edges[edge("first/main.ts", "first/local.ts")]);
        assert!(!folder.edges[edge("first/main.ts", "second/next.ts")]);

        let file = Focus::new(&view, Some(Selection::Node(node("first/main.ts")))).unwrap();
        assert!(file.nodes[node("first/main.ts")]);
        assert!(file.nodes[node("second/next.ts")]);
        assert!(file.nodes[node("second/caller.ts")]);
        assert!(!file.nodes[node("first/spare.ts")]);
        assert!(!file.nodes[node("second/indirect.ts")]);
        assert!(file.edges[edge("second/caller.ts", "first/main.ts")]);
        assert!(file.edges[edge("first/main.ts", "second/next.ts")]);
        assert!(!file.edges[edge("first/local.ts", "second/next.ts")]);
        assert!(!file.edges[edge("first", "second")]);
        assert!(Focus::new(&view, None).is_none());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_enclosing_folder_leaves_its_children_in_the_same_3d_layout() {
        use crate::code_map::project::Project;
        let root = std::env::temp_dir().join(format!("camux-enclosure-{}", std::process::id()));
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/main.ts"), "import './shared';").unwrap();
        for file in ["shared.ts", "tool.ts", "config.ts", "data.ts"] {
            std::fs::write(root.join("src").join(file), "export {};").unwrap();
        }
        let project = Project::scan(&root, false).unwrap();
        let overview = project.overview();
        let src = &overview.nodes[0];
        let inside = project.view(src.scope.clone());
        let nested = Scene::new(&overview);
        let direct = Scene::new(&inside);
        assert!(nested.bodies[0].enclosure);
        assert_eq!(nested.distance, direct.distance);
        assert_eq!(nested.fit, direct.fit);
        let enclosure = nested.bodies[0];
        for (a, b) in nested.bodies[src.children.clone()]
            .iter()
            .zip(&direct.bodies)
        {
            assert_eq!(a.center, b.center);
            let offset = a.center - enclosure.center;
            assert!(enclosure.half.x - offset.x.abs() - a.half.x >= ENCLOSURE_PADDING.x - 0.001);
            assert!(enclosure.half.y - offset.y.abs() - a.half.y >= ENCLOSURE_PADDING.y - 0.001);
            assert!(enclosure.half.z - offset.z.abs() - a.half.z >= ENCLOSURE_PADDING.z - 0.001);
        }
        let y = direct.bodies[0].center.y;
        assert!(
            direct.bodies[1..]
                .iter()
                .any(|body| (body.center.y - y).abs() > 1.0)
        );
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn file_depth_increases_with_lines_and_stops_at_the_cap() {
        assert_eq!(file_half_depth(0), file_half_depth(100));
        assert!(file_half_depth(100) < file_half_depth(101));
        assert!(file_half_depth(101) < file_half_depth(500));
        assert!(file_half_depth(500) < file_half_depth(MAX_THICKNESS_LINES));
        assert_eq!(
            file_half_depth(MAX_THICKNESS_LINES),
            file_half_depth(20_000)
        );
    }

    #[test]
    fn file_subtitles_use_the_full_width_and_keep_room_above_the_footer() {
        let root = std::env::temp_dir().join(format!("camux-card-subtitle-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("worker.rs"), "fn main() {}").unwrap();
        let mut view = Project::scan(&root, false).unwrap().overview();
        let node = &mut view.nodes[0];
        node.scope.name = "background_worker_dispatch_and_state.rs".to_owned();
        let file = FileCard {
            lines: Some(12345),
            created: Some("11-26".to_owned()),
            updated: Some("11-27".to_owned()),
            ..Default::default()
        };
        let mut output = egui::Context::default().run_ui(egui::RawInput::default(), |ui| {
            let page = FilePageText::layout(
                ui.painter(),
                node,
                &file,
                Palette::for_ui(ui),
                vec2(58.0, 61.0),
                true,
                Some("Tracks edits"),
            );
            let body = page.body.unwrap();
            let footer = page.footer.unwrap();
            assert_eq!(body.galley.job.wrap.max_width, page.size.x - FACE_PADDING.x);
            assert_eq!(body.scale, 1.0);
            assert!(footer.scale < 1.0);
            assert!(
                page.title.size().y + body.size().y + footer.size().y + 2.0 * FilePageText::GAP
                    <= page.size.y - FACE_PADDING.y
            );
        });
        output.textures_delta.clear();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn full_card_subtext_fits_in_small_spaces_without_elision() {
        let mut output = egui::Context::default().run_ui(egui::RawInput::default(), |ui| {
            for (title, align) in [
                ("file_with_a_long_import_resolution_name.ts", egui::Align::Min),
                ("Primary Customer Identity and Access Database", egui::Align::Center),
            ] {
                let bounds = vec2(52.0, 24.0);
                let text = fit_text(ui.painter(), title, Color32::WHITE, bounds, NODE_TITLE_SIZE, align);
                assert_eq!(text.galley.text(), title);
                assert!(!text.galley.elided);
                assert!(text.size().x <= bounds.x + 0.001 && text.size().y <= bounds.y + 0.001);
            }
            for description in [
                "Reads source files and resolves imports between local code modules",
                "Reads source files and resolves imports between local code modules, preserving the source references and recording the full dependency graph.",
            ] {
                let text = fit_subtext(ui.painter(), description, Color32::WHITE, 46.0, 15.0, egui::Align::Min).unwrap();
                assert_eq!(text.galley.text(), description);
                assert!(!text.galley.elided);
                assert!(text.scale > 0.0);
                assert!(text.size().x <= 46.001);
                assert!(text.size().y <= 15.001);
            }
        });
        output.textures_delta.clear();
    }

    #[test]
    fn face_text_scales_with_its_box_and_stays_inside_the_front() {
        let body = Body::solid(Point::new(1.0, 2.0, 3.0), 0.82);
        let camera = Camera {
            yaw: -0.9,
            pitch: 0.50,
            ..Camera::default()
        };
        let projection = Projection::new(camera, Pos2::ZERO, 24.0, 36.0);
        let zoomed_projection = Projection::new(camera, Pos2::new(10.0, 40.0), 60.0, 36.0);
        let corners = body.corners();
        let page_size = vec2(90.0, 110.0);
        let front = FaceText::new(FILE_FRONT.map(|id| corners[id]), page_size, &projection);
        let zoomed = FaceText::new(
            FILE_FRONT.map(|id| corners[id]),
            page_size,
            &zoomed_projection,
        );
        for (a, b) in [
            (vec2(5.0, 5.0), vec2(15.0, 5.0)),
            (vec2(80.0, 90.0), vec2(80.0, 100.0)),
        ] {
            let before = front.project(a).distance(front.project(b));
            let after = zoomed.project(a).distance(zoomed.project(b));
            assert!((after / before - 2.5).abs() < 0.001);
            let shape = BoxShape::new(0, body, &zoomed_projection);
            assert!(shape.faces[3].visible());
            assert!(shape.depth_at(zoomed.project(a)).is_some());
            assert!(shape.depth_at(zoomed.project(b)).is_some());
        }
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
