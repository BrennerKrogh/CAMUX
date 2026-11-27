use std::ops::{Add, Mul, Sub};

use super::project::Edge;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Point {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

impl Point {
    pub const fn new(x: f32, y: f32, z: f32) -> Self {
        Self { x, y, z }
    }

    pub fn length(self) -> f32 {
        (self.x * self.x + self.y * self.y + self.z * self.z).sqrt()
    }
}

impl Add for Point {
    type Output = Self;
    fn add(self, other: Self) -> Self {
        Self::new(self.x + other.x, self.y + other.y, self.z + other.z)
    }
}

impl Sub for Point {
    type Output = Self;
    fn sub(self, other: Self) -> Self {
        Self::new(self.x - other.x, self.y - other.y, self.z - other.z)
    }
}

impl Mul<f32> for Point {
    type Output = Self;
    fn mul(self, factor: f32) -> Self {
        Self::new(self.x * factor, self.y * factor, self.z * factor)
    }
}

pub(super) fn positions(count: usize, edges: &[Edge]) -> Vec<Point> {
    if count <= 1 {
        return vec![Point::default(); count];
    }

    let mut weights = vec![vec![0usize; count]; count];
    for edge in edges {
        weights[edge.from][edge.to] += edge.count();
        weights[edge.to][edge.from] += edge.count();
    }
    let mut paths: Vec<Vec<f32>> = weights
        .iter()
        .enumerate()
        .map(|(from, row)| {
            row.iter()
                .enumerate()
                .map(|(to, &weight)| match weight {
                    _ if from == to => 0.0,
                    0 => f32::INFINITY,
                    _ => 7.8 - 2.6 * (weight as f32).ln().min(4.0) / 4.0,
                })
                .collect()
        })
        .collect();
    // The shortest chain of imports keeps indirect neighbors near their cluster.
    for via in 0..count {
        for from in 0..count {
            for to in 0..count {
                paths[from][to] = paths[from][to].min(paths[from][via] + paths[via][to]);
            }
        }
    }

    let mut springs = Vec::new();
    for from in 0..count {
        for to in from + 1..count {
            let (distance, strength) = match weights[from][to] {
                0 if paths[from][to].is_infinite() => (16.0, 0.5),
                0 => ((paths[from][to] * 0.85).clamp(9.0, 14.0), 0.35),
                weight => (paths[from][to], 0.9 + (weight as f32).ln().min(4.0) * 0.2),
            };
            springs.push((from, to, distance, strength));
        }
    }

    // Seed on a sphere so the relaxation never starts in a flat or pinned arrangement.
    let mut points: Vec<_> = (0..count)
        .map(|index| {
            let y = 1.0 - 2.0 * (index as f32 + 0.5) / count as f32;
            let radius = (1.0 - y * y).sqrt();
            let (sin, cos) = (0.7 + index as f32 * 2.399_963).sin_cos();
            Point::new(radius * cos, y, radius * sin) * 6.0
        })
        .collect();
    let mut force = vec![Point::default(); count];
    for step in 0..160 {
        force.fill(Point::default());
        for &(from, to, rest, strength) in &springs {
            let delta = points[to] - points[from];
            let distance = delta.length().max(0.001);
            let pull = delta * (strength * (distance - rest) / distance);
            force[from] = force[from] + pull;
            force[to] = force[to] - pull;
        }
        let rate = (0.34 - 0.24 * step as f32 / 160.0) / (count - 1) as f32;
        for (point, force) in points.iter_mut().zip(&force) {
            *point = *point + *force * rate;
        }
    }

    let center = points
        .iter()
        .copied()
        .fold(Point::default(), |sum, point| sum + point)
        * (1.0 / count as f32);
    for point in &mut points {
        *point = *point - center;
    }
    points
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::code_map::project::FileImport;

    fn edge(from: usize, to: usize, count: usize) -> Edge {
        Edge {
            from,
            to,
            imports: vec![
                FileImport {
                    source: from,
                    target: to,
                    line: 1
                };
                count
            ],
        }
    }

    #[test]
    fn strong_import_clusters_are_closer_and_isolated_nodes_repel_in_three_dimensions() {
        let points = positions(
            6,
            &[
                edge(0, 1, 30),
                edge(1, 0, 20),
                edge(1, 2, 1),
                edge(3, 4, 24),
            ],
        );
        let distance = |a: usize, b: usize| (points[a] - points[b]).length();
        assert!(distance(0, 1) < distance(1, 2));
        assert!(distance(0, 2) < distance(0, 4));
        assert!(distance(3, 4) < distance(3, 2));
        assert!(distance(5, 3) > distance(1, 2));
        assert!(distance(0, 1) > 3.5);
        let a = points[1] - points[0];
        let b = points[2] - points[0];
        let c = points[3] - points[0];
        let volume = a.x * (b.y * c.z - b.z * c.y)
            + a.y * (b.z * c.x - b.x * c.z)
            + a.z * (b.x * c.y - b.y * c.x);
        assert!(volume.abs() > 5.0);
    }

    #[test]
    fn disconnected_nodes_keep_space_between_them() {
        let points = positions(6, &[]);
        assert_eq!(points, positions(6, &[]));
        for (index, point) in points.iter().enumerate() {
            for &other in &points[index + 1..] {
                assert!((*point - other).length() > 10.0);
            }
        }
    }
}
