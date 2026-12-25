use crate::{DuckpanelMask, Rect};
use bevy_camera::{Camera, RenderTarget, primitives::Aabb, visibility::InheritedVisibility};
use bevy_ecs::{prelude::*, system::SystemParam};
use bevy_text::EditableText;
use bevy_transform::components::GlobalTransform;
use bevy_ui::{ComputedNode, ComputedUiTargetCamera, UiGlobalTransform};
use bevy_window::{PrimaryWindow, Window, WindowRef};

type UiBounds = (
    &'static ComputedNode,
    &'static UiGlobalTransform,
    &'static ComputedUiTargetCamera,
);
type WorldBounds = (&'static GlobalTransform, &'static Aabb);
type Candidates<'w, 's> = Query<
    'w,
    's,
    (
        Has<DuckpanelMask>,
        Option<&'static InheritedVisibility>,
        Option<UiBounds>,
        Option<WorldBounds>,
    ),
    Or<(With<DuckpanelMask>, With<EditableText>)>,
>;
type Frame = (Vec<Rect>, (u32, u32));

#[derive(SystemParam)]
pub(crate) struct RegionQuery<'w, 's> {
    windows: Query<'w, 's, (Entity, &'static Window), With<PrimaryWindow>>,
    cameras: Query<
        'w,
        's,
        (
            &'static Camera,
            &'static RenderTarget,
            &'static GlobalTransform,
        ),
    >,
    candidates: Candidates<'w, 's>,
}
impl RegionQuery<'_, '_> {
    pub(crate) fn primary(&self) -> Result<(Entity, (u32, u32)), &'static str> {
        let (primary, window) = self.windows.single().map_err(|_| "no primary window")?;
        Ok((primary, (window.physical_width(), window.physical_height())))
    }
    pub(crate) fn gather(&self) -> Result<Frame, &'static str> {
        let (primary, size) = self.primary()?;
        let on_primary = |target: &RenderTarget| {
            matches!(target, RenderTarget::Window(WindowRef::Primary))
                || matches!(target,RenderTarget::Window(WindowRef::Entity(e)) if *e==primary)
        };
        let mut rects = Vec::new();
        for (marked, visibility, ui, world) in &self.candidates {
            if visibility.is_some_and(|v| !v.get()) {
                continue;
            }
            if let Some((node, transform, target)) = ui {
                let Some(id) = target.get() else { continue };
                const INVALID: &str = "UI target is not the primary window";
                let (camera, target, _) = self.cameras.get(id).map_err(|_| INVALID)?;
                if !camera.is_active {
                    continue;
                }
                if !on_primary(target) || camera.viewport.is_some() {
                    return Err(INVALID);
                }
                let half = node.size * 0.5;
                let mut bounds = Bounds::new();
                for x in [-half.x, half.x] {
                    for y in [-half.y, half.y] {
                        let p = transform.transform_point2([x, y].into());
                        bounds.add(p.x, p.y)?;
                    }
                }
                bounds.push(size, &mut rects);
            } else if marked {
                let (transform, aabb) = world.ok_or("marked entity has no bounds")?;
                for (camera, target, view) in &self.cameras {
                    if !camera.is_active || !on_primary(target) {
                        continue;
                    }
                    if camera.viewport.is_some() {
                        return Err("camera has a custom viewport");
                    }
                    let pixels = camera
                        .computed
                        .target_info
                        .as_ref()
                        .ok_or("camera has no target info")?
                        .physical_size;
                    if (pixels.x, pixels.y) != size {
                        return Err("camera size differs from the window");
                    }
                    let pixels = pixels.as_vec2();
                    let mut bounds = Bounds::new();
                    let mut behind = 0;
                    let mut beyond_far = 0;
                    let clip_w = camera.computed.clip_from_view.row(3);
                    let view_from_world = view.affine().inverse();
                    let min = aabb.center - aabb.half_extents;
                    let max = aabb.center + aabb.half_extents;
                    for x in [min.x, max.x] {
                        for y in [min.y, max.y] {
                            for z in [min.z, max.z] {
                                let point = transform.transform_point([x, y, z].into());
                                let ndc = camera
                                    .world_to_ndc(view, point)
                                    .filter(|p| p.is_finite())
                                    .ok_or("invalid camera projection")?;
                                // Reverse Z puts the near plane at 1. Perspective points behind
                                // the eye can also project to negative depth.
                                let w =
                                    clip_w.dot(view_from_world.transform_point3(point).extend(1.));
                                if !w.is_finite() {
                                    return Err("invalid camera projection");
                                }
                                if ndc.z > 1. || w <= 0. {
                                    behind += 1;
                                    continue;
                                }
                                if ndc.z < 0. {
                                    beyond_far += 1;
                                    continue;
                                }
                                bounds.add(
                                    (1. + ndc.x) * 0.5 * pixels.x,
                                    (1. - ndc.y) * 0.5 * pixels.y,
                                )?;
                            }
                        }
                    }
                    match (behind, beyond_far) {
                        (8, 0) | (0, 8) => continue,
                        (0, 0) => bounds.push(size, &mut rects),
                        _ => return Err("marked entity crosses a camera plane"),
                    }
                }
            }
        }
        Ok((rects, size))
    }
}

struct Bounds {
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
}
impl Bounds {
    fn new() -> Self {
        Self {
            left: f32::INFINITY,
            top: f32::INFINITY,
            right: f32::NEG_INFINITY,
            bottom: f32::NEG_INFINITY,
        }
    }
    fn add(&mut self, x: f32, y: f32) -> Result<(), &'static str> {
        if !x.is_finite() || !y.is_finite() {
            return Err("non-finite mask bounds");
        }
        self.left = self.left.min(x);
        self.top = self.top.min(y);
        self.right = self.right.max(x);
        self.bottom = self.bottom.max(y);
        Ok(())
    }
    fn push(self, (w, h): (u32, u32), rects: &mut Vec<Rect>) {
        // Float-to-unsigned casts saturate at zero.
        let x = (self.left.floor() - 1.) as u32;
        let y = (self.top.floor() - 1.) as u32;
        let right = ((self.right.ceil() + 1.) as u32).min(w);
        let bottom = ((self.bottom.ceil() + 1.) as u32).min(h);
        if x < right && y < bottom {
            rects.push(Rect {
                x,
                y,
                width: right - x,
                height: bottom - y,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::{
        math::{Affine2, Mat4, Vec2, Vec3A},
        reflect::{PartialReflect, ReflectMut},
    };
    use bevy_ecs::system::SystemState;

    fn scene() -> (World, Entity) {
        let mut w = World::new();
        let window = w
            .spawn((
                PrimaryWindow,
                Window {
                    resolution: (128, 64).into(),
                    ..Default::default()
                },
            ))
            .id();
        let cam = w
            .spawn((camera(), RenderTarget::Window(WindowRef::Entity(window))))
            .id();
        (w, cam)
    }
    fn camera() -> Camera {
        let mut c = Camera::default();
        c.computed.clip_from_view = Mat4::IDENTITY;
        c.computed.target_info = Some(bevy_camera::RenderTargetInfo {
            physical_size: [128, 64].into(),
            scale_factor: 2.,
        });
        c
    }
    fn ui(cam: Option<Entity>, transform: Affine2) -> impl Bundle {
        let mut target = ComputedUiTargetCamera::default();
        let ReflectMut::Struct(fields) = target.reflect_mut() else {
            panic!()
        };
        fields.field_mut("camera").unwrap().apply(&cam);
        (
            ComputedNode {
                size: Vec2::new(10., 4.),
                ..Default::default()
            },
            UiGlobalTransform::from(transform),
            target,
            InheritedVisibility::VISIBLE,
        )
    }
    fn mark(w: &mut World, z: f32) {
        w.spawn((
            DuckpanelMask,
            GlobalTransform::from_xyz(0., 0.25, z),
            Aabb {
                center: Vec3A::ZERO,
                half_extents: Vec3A::splat(0.25),
            },
        ));
    }
    fn gather(w: &mut World) -> Result<Vec<[u32; 4]>, &'static str> {
        let mut state = SystemState::<RegionQuery>::new(w);
        let (rects, size) = state.get(w).unwrap().gather()?;
        assert_eq!(size, (128, 64));
        Ok(rects
            .into_iter()
            .map(|r| [r.x, r.y, r.width, r.height])
            .collect())
    }
    #[test]
    fn rotated_scaled_node() {
        let (mut w, c) = scene();
        let t = Affine2::from_cols(Vec2::Y * 2., -Vec2::X, Vec2::splat(20.));
        w.spawn((DuckpanelMask, ui(Some(c), t)));
        assert_eq!(gather(&mut w), Ok(vec![[17, 9, 6, 22]]));
    }
    #[test]
    fn text_input() {
        let (mut w, c) = scene();
        w.spawn((
            EditableText::default(),
            ui(Some(c), Affine2::from_translation(Vec2::splat(10.))),
        ));
        w.spawn(EditableText::default());
        assert_eq!(gather(&mut w), Ok(vec![[4, 7, 12, 6]]));
    }
    #[test]
    fn clips_and_drops() {
        let (mut w, c) = scene();
        for x in [0.5, 150.] {
            w.spawn((
                DuckpanelMask,
                ui(Some(c), Affine2::from_translation(Vec2::new(x, 63.5))),
            ));
        }
        assert_eq!(gather(&mut w), Ok(vec![[0, 60, 7, 4]]));
    }
    #[test]
    fn skipped() {
        let (mut w, c) = scene();
        assert_eq!(gather(&mut w), Ok(vec![]));
        w.spawn((DuckpanelMask, InheritedVisibility::HIDDEN));
        w.spawn((DuckpanelMask, ui(None, Affine2::IDENTITY)));
        w.entity_mut(c).get_mut::<Camera>().unwrap().is_active = false;
        w.spawn((DuckpanelMask, ui(Some(c), Affine2::IDENTITY)));
        assert_eq!(gather(&mut w), Ok(vec![]));
    }
    #[test]
    fn wrong_target() {
        let (mut w, c) = scene();
        w.entity_mut(c).insert(RenderTarget::None {
            size: Default::default(),
        });
        w.spawn((DuckpanelMask, ui(Some(c), Affine2::IDENTITY)));
        assert_eq!(gather(&mut w), Err("UI target is not the primary window"));
    }
    #[test]
    fn missing_camera() {
        let (mut w, c) = scene();
        w.despawn(c);
        w.spawn((DuckpanelMask, ui(Some(c), Affine2::IDENTITY)));
        assert_eq!(gather(&mut w), Err("UI target is not the primary window"));
    }
    #[test]
    fn ui_viewport() {
        let (mut w, c) = scene();
        w.get_mut::<Camera>(c).unwrap().viewport = Some(Default::default());
        w.spawn((DuckpanelMask, ui(Some(c), Affine2::IDENTITY)));
        assert_eq!(gather(&mut w), Err("UI target is not the primary window"));
    }
    #[test]
    fn world_viewport() {
        let (mut w, c) = scene();
        w.get_mut::<Camera>(c).unwrap().viewport = Some(Default::default());
        mark(&mut w, 0.5);
        assert!(gather(&mut w).is_err());
    }
    #[test]
    fn mismatched_camera_size() {
        let (mut w, c) = scene();
        w.get_mut::<Camera>(c)
            .unwrap()
            .computed
            .target_info
            .as_mut()
            .unwrap()
            .physical_size
            .x += 1;
        mark(&mut w, 0.5);
        assert_eq!(gather(&mut w), Err("camera size differs from the window"));
    }
    #[test]
    fn irrelevant_world_cameras() {
        let (mut w, c) = scene();
        w.get_mut::<Camera>(c).unwrap().is_active = false;
        w.spawn((
            camera(),
            RenderTarget::None {
                size: Default::default(),
            },
        ));
        mark(&mut w, 0.5);
        assert!(gather(&mut w).unwrap().is_empty());
    }
    #[test]
    fn missing_target_info() {
        let (mut w, c) = scene();
        w.get_mut::<Camera>(c).unwrap().computed.target_info = None;
        mark(&mut w, 0.5);
        assert!(gather(&mut w).is_err());
    }
    #[test]
    fn projection() {
        let (mut w, _) = scene();
        mark(&mut w, 0.5);
        assert_eq!(gather(&mut w), Ok(vec![[47, 15, 34, 18]]));
        w.spawn((camera(), GlobalTransform::from_xyz(-0.5, 0., 0.)));
        let mut boxes = gather(&mut w).unwrap();
        boxes.sort();
        assert_eq!(boxes, [[47, 15, 34, 18], [79, 15, 34, 18]]);
    }
    #[test]
    fn behind() {
        let (mut w, c) = scene();
        mark(&mut w, 2.);
        assert_eq!(gather(&mut w), Ok(vec![]));
        w.get_mut::<Camera>(c).unwrap().computed.clip_from_view =
            bevy_camera::CameraProjection::get_clip_from_view(
                &bevy_camera::PerspectiveProjection::default(),
            );
        assert_eq!(gather(&mut w), Ok(vec![]));
    }
    #[test]
    fn straddling() {
        let (mut w, _) = scene();
        mark(&mut w, 1.);
        assert_eq!(gather(&mut w), Err("marked entity crosses a camera plane"));
    }
    #[test]
    fn missing_bounds() {
        let (mut w, _) = scene();
        w.spawn(DuckpanelMask);
        assert_eq!(gather(&mut w), Err("marked entity has no bounds"));
    }
    #[test]
    fn missing_window() {
        assert_eq!(gather(&mut World::new()), Err("no primary window"));
    }
    #[test]
    fn invalid_ui() {
        let (mut w, c) = scene();
        w.spawn((
            DuckpanelMask,
            ui(Some(c), Affine2::from_translation(Vec2::NAN)),
        ));
        assert!(gather(&mut w).is_err());
    }
    #[test]
    fn invalid_projection() {
        let (mut w, _) = scene();
        mark(&mut w, f32::NAN);
        assert!(gather(&mut w).is_err());
    }

    #[test]
    fn spans_both_planes() {
        let (mut w, _) = scene();
        mark(&mut w, 0.5);
        w.query::<&mut Aabb>()
            .single_mut(&mut w)
            .unwrap()
            .half_extents
            .z = 1.;
        assert_eq!(gather(&mut w), Err("marked entity crosses a camera plane"));
    }
}
