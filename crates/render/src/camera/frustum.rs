use super::{Camera, Mat4, Vec3, add3, dot3};

/// Visibility slack in world units for the extracted planes.
const FRUSTUM_EPSILON: f32 = 1e-3;

/// Six normalized clip planes, in source space, extracted from a
/// view-projection matrix.
#[derive(Clone, Copy)]
pub struct Frustum {
    planes: [[f32; 4]; 6],
    /// Source-to-centred shift the shader applies before projecting.
    offset: Vec3,
}

impl Frustum {
    /// Gribb/Hartmann extraction for wgpu clip space (`z` in `[0, 1]`).
    pub(in super::super) fn from_view_projection(matrix: &Mat4, offset: Vec3) -> Self {
        let row = |index: usize| {
            [
                matrix[index],
                matrix[4 + index],
                matrix[8 + index],
                matrix[12 + index],
            ]
        };
        let [x, y, z, w] = [row(0), row(1), row(2), row(3)];
        let mut planes = [
            [w[0] + x[0], w[1] + x[1], w[2] + x[2], w[3] + x[3]],
            [w[0] - x[0], w[1] - x[1], w[2] - x[2], w[3] - x[3]],
            [w[0] + y[0], w[1] + y[1], w[2] + y[2], w[3] + y[3]],
            [w[0] - y[0], w[1] - y[1], w[2] - y[2], w[3] - y[3]],
            z,
            [w[0] - z[0], w[1] - z[1], w[2] - z[2], w[3] - z[3]],
        ];
        for plane in &mut planes {
            let normal = [plane[0], plane[1], plane[2]];
            let length = dot3(normal, normal).sqrt();
            if length > 0.0 {
                for value in plane.iter_mut() {
                    *value /= length;
                }
            }
        }
        Self { planes, offset }
    }

    /// `true` unless the box lies entirely outside one plane.
    pub fn intersects_aabb(&self, min: Vec3, max: Vec3) -> bool {
        let offset = self.offset;
        let min = add3(min, offset);
        let max = add3(max, offset);
        self.planes.iter().all(|plane| {
            let farthest: Vec3 = std::array::from_fn(|axis| {
                if plane[axis] >= 0.0 {
                    max[axis]
                } else {
                    min[axis]
                }
            });
            dot3([plane[0], plane[1], plane[2]], farthest) + plane[3] >= -FRUSTUM_EPSILON
        })
    }
}

impl Camera {
    /// Source-space planes for culling batch bounds, which are reported in
    /// source coordinates.
    pub fn frustum(&self) -> Frustum {
        let frame = self.frame_camera(false);
        Frustum::from_view_projection(&frame.view_projection, frame.offset)
    }
}

#[cfg(test)]
mod tests {
    use super::super::{add3, mul3, tests::model_camera};

    #[test]
    fn frustum_contains_a_box_in_front_of_the_camera() {
        let camera = model_camera();
        let frustum = camera.frustum();
        assert!(
            frustum.intersects_aabb([-0.25; 3], [0.25; 3]),
            "a box at the orbit target must be visible"
        );
        let target = camera.look_target();
        let min = [target[0] - 0.5, target[1] - 0.5, target[2] - 0.5];
        let max = [target[0] + 0.5, target[1] + 0.5, target[2] + 0.5];
        assert!(frustum.intersects_aabb(min, max));
    }

    #[test]
    fn frustum_intersects_far_from_the_origin() {
        let mut camera = model_camera();
        let base = [15_000_000.0, 70.0, 15_000_000.0];
        camera.set_model_bounds(base, add3(base, [2.0; 3]));
        let target = camera.look_target();
        assert!(
            camera
                .frustum()
                .intersects_aabb(add3(target, [-0.5; 3]), add3(target, [0.5; 3]))
        );
    }

    #[test]
    fn frustum_rejects_a_box_behind_the_eye() {
        let camera = model_camera();
        let centre = add3(camera.eye_position(), mul3(camera.forward(), -5.0));
        let min = [centre[0] - 0.5, centre[1] - 0.5, centre[2] - 0.5];
        let max = [centre[0] + 0.5, centre[1] + 0.5, centre[2] + 0.5];
        assert!(!camera.frustum().intersects_aabb(min, max));
    }
}
