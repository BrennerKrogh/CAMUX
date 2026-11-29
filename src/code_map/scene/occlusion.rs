//! Screen-space occlusion for labels and viewport queries.

use eframe::egui::{Pos2, Rect, Vec2, epaint::Vertex};

use super::{BoxShape, Face, cross};

#[derive(Default)]
pub(super) struct Occlusion {
    faces: Vec<Cover>,
}

struct Cover {
    polygon: Vec<Pos2>,
    bounds: Rect,
}

impl Occlusion {
    pub(super) fn new(surface: &Face, bounds: Rect, boxes: &[BoxShape], owner: usize) -> Self {
        let mut faces = Vec::new();
        for shape in boxes.iter().filter(|shape| {
            shape.id != owner && !shape.enclosure && shape.bounds.intersects(bounds)
        }) {
            for face in shape.faces.iter().filter(|face| face.visible()) {
                if !Rect::from_points(&face.polygon).intersects(bounds) {
                    continue;
                }
                // Both perspective depths are affine on screen. Clip the card
                // face to the part in front of the surface being tested.
                let (_, polygon) = split(
                    &face.polygon,
                    |pos| face.depth_at(pos) - surface.depth_at(pos) - 0.00005,
                    |a, b, t| a.lerp(b, t),
                );
                if polygon.len() >= 3 {
                    faces.push(Cover {
                        bounds: Rect::from_points(&polygon),
                        polygon,
                    });
                }
            }
        }
        Self { faces }
    }

    pub(super) fn contains(&self, pos: Pos2) -> bool {
        self.faces.iter().any(|face| {
            face.bounds.contains(pos) && face.edges().all(|(a, b)| cross(b - a, pos - a) <= 0.0)
        })
    }

    pub(super) fn intersects(&self, bounds: Rect) -> bool {
        self.faces.iter().any(|face| face.bounds.intersects(bounds))
    }

    pub(super) fn visible_in(&self, face: &Face, viewport: Rect, panel: Option<Rect>) -> bool {
        let mut polygon = face.polygon.to_vec();
        for (a, b) in Cover::rectangle(viewport).edges() {
            (polygon, _) = split(
                &polygon,
                |pos| cross(b - a, pos - a),
                |a, b, t| a.lerp(b, t),
            );
        }
        let mut pieces = vec![polygon];
        let mut remaining = Vec::new();
        let panel = panel.map(Cover::rectangle);
        for cover in self.faces.iter().chain(&panel) {
            subtract(
                &mut pieces,
                &mut remaining,
                cover,
                |pos| pos,
                |a, b, t| a.lerp(b, t),
            );
            if pieces.is_empty() {
                return false;
            }
        }
        pieces.iter().any(|polygon| {
            let Some((&first, tail)) = polygon.split_first() else {
                return false;
            };
            tail.windows(2)
                .map(|edge| cross(edge[0] - first, edge[1] - first))
                .sum::<f32>()
                .abs()
                > 0.02
        })
    }

    pub(super) fn clip(
        &self,
        vertices: &[Vertex],
        indices: &[u32],
        origin: Vec2,
    ) -> (Vec<Vertex>, Vec<u32>) {
        let mut visible = Vec::new();
        let mut output_indices = Vec::new();
        for triangle in indices.chunks_exact(3) {
            let triangle = [
                vertices[triangle[0] as usize],
                vertices[triangle[1] as usize],
                vertices[triangle[2] as usize],
            ];
            let mut pieces = vec![triangle.to_vec()];
            let mut remaining = Vec::new();
            let bounds = Rect::from_points(&triangle.map(|vertex| vertex.pos + origin));
            for face in self
                .faces
                .iter()
                .filter(|face| face.bounds.intersects(bounds))
            {
                subtract(
                    &mut pieces,
                    &mut remaining,
                    face,
                    |vertex| vertex.pos + origin,
                    interpolate_vertex,
                );
                if pieces.is_empty() {
                    break;
                }
            }
            for piece in pieces {
                let start = visible.len() as u32;
                for i in 2..piece.len() as u32 {
                    output_indices.extend([start, start + i - 1, start + i]);
                }
                visible.extend(piece);
            }
        }
        (visible, output_indices)
    }
}

impl Cover {
    fn rectangle(bounds: Rect) -> Self {
        Self {
            polygon: vec![
                bounds.left_top(),
                bounds.left_bottom(),
                bounds.right_bottom(),
                bounds.right_top(),
            ],
            bounds,
        }
    }
    fn edges(&self) -> impl Iterator<Item = (Pos2, Pos2)> + '_ {
        self.polygon
            .iter()
            .copied()
            .zip(self.polygon.iter().copied().cycle().skip(1))
    }
}

fn subtract<T: Copy>(
    pieces: &mut Vec<Vec<T>>,
    remaining: &mut Vec<Vec<T>>,
    cover: &Cover,
    position: impl Fn(T) -> Pos2,
    interpolate: impl Fn(T, T, f32) -> T + Copy,
) {
    for mut piece in pieces.drain(..) {
        // Keep the fragments outside the convex cover's half-planes.
        for (a, b) in cover.edges() {
            let (inside, outside) = split(
                &piece,
                |vertex| cross(b - a, position(vertex) - a),
                interpolate,
            );
            if outside.len() >= 3 {
                remaining.push(outside);
            }
            piece = inside;
            if piece.len() < 3 {
                break;
            }
        }
    }
    std::mem::swap(pieces, remaining);
}

fn split<T: Copy>(
    polygon: &[T],
    signed_distance: impl Fn(T) -> f32,
    interpolate: impl Fn(T, T, f32) -> T,
) -> (Vec<T>, Vec<T>) {
    let mut negative = Vec::new();
    let mut positive = Vec::new();
    let Some(&last) = polygon.last() else {
        return (negative, positive);
    };
    let (mut previous, mut before) = (last, signed_distance(last));
    for &current in polygon {
        let after = signed_distance(current);
        if (before > 0.0) != (after > 0.0) {
            let edge = interpolate(previous, current, before / (before - after));
            negative.push(edge);
            positive.push(edge);
        }
        if after > 0.0 {
            positive.push(current);
        } else {
            negative.push(current);
        }
        (previous, before) = (current, after);
    }
    (negative, positive)
}

fn interpolate_vertex(a: Vertex, b: Vertex, t: f32) -> Vertex {
    Vertex {
        pos: a.pos.lerp(b.pos, t),
        uv: a.uv.lerp(b.uv, t),
        color: a.color.lerp_to_gamma(b.color, t),
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Body, Camera, Projection, layout::Point};
    use super::*;

    #[test]
    fn foreground_faces_cut_the_label_and_its_hit_area() {
        let camera = Camera {
            yaw: 0.0,
            pitch: 0.0,
            ..Camera::default()
        };
        let projection = Projection::new(camera, Pos2::ZERO, 10.0, 50.0);
        let mut group = Body::solid(Point::default(), 4.0);
        group.enclosure = true;
        let group = BoxShape::new(0, group, &projection);
        let foreground = BoxShape::new(1, Body::solid(Point::new(0.0, 0.0, 4.0), 1.0), &projection);
        let background = BoxShape::new(
            2,
            Body::solid(Point::new(-3.5, 0.0, -8.0), 1.0),
            &projection,
        );
        let right_edge = foreground.bounds.right();
        let left_edge = foreground.bounds.left();
        let mask = Occlusion::new(
            &group.faces[3],
            group.bounds,
            &[foreground, background],
            group.id,
        );
        assert!(mask.contains(Pos2::ZERO));
        assert!(!mask.contains(Pos2::new(-30.0, 0.0)));

        let vertices = [
            Vertex {
                pos: Pos2::new(-45.0, -5.0),
                ..Default::default()
            },
            Vertex {
                pos: Pos2::new(45.0, -5.0),
                ..Default::default()
            },
            Vertex {
                pos: Pos2::new(0.0, 5.0),
                ..Default::default()
            },
        ];
        let (visible, triangles) = mask.clip(&vertices, &[0, 1, 2], Vec2::ZERO);
        assert!(visible.iter().any(|vertex| vertex.pos.x < left_edge));
        assert!(visible.iter().any(|vertex| vertex.pos.x > right_edge));
        assert!(triangles.chunks_exact(3).all(|triangle| {
            let x = triangle.iter().map(|&index| visible[index as usize].pos.x);
            x.clone().all(|x| x <= left_edge + 0.001) || x.clone().all(|x| x >= right_edge - 0.001)
        }));
    }
}
