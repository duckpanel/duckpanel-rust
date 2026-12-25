use super::*;
use crate::regions::RegionQuery;
use bevy_render::{
    render_resource::TextureFormat,
    view::screenshot::{Screenshot, ScreenshotCaptured},
};

#[derive(Resource)]
struct Capture {
    flight: Option<(Entity, Entity)>,
    undrawn_warned: Arc<AtomicBool>,
    warned: Vec<&'static str>,
    logger: Arc<dyn Fn(&str) + Send + Sync>,
}
impl Capture {
    fn warn(&mut self, reason: &'static str) {
        if !self.warned.contains(&reason) {
            self.warned.push(reason);
            let _ = catch_unwind(AssertUnwindSafe(|| {
                (self.logger)(&format!("duckpanel: screenshot skipped: {reason}"))
            }));
        }
    }
}

pub(super) fn install(app: &mut App, options: &Options) {
    app.insert_resource(Capture {
        flight: None,
        undrawn_warned: Arc::default(),
        warned: vec![],
        logger: options.logger.clone(),
    })
    .add_systems(
        bevy_app::PostUpdate,
        capture
            .after(bevy_ui::UiSystems::PostLayout)
            .after(bevy_transform::TransformSystems::Propagate)
            .after(bevy_camera::visibility::VisibilitySystems::CalculateBounds)
            .after(bevy_camera::CameraUpdateSystems),
    );
}

fn capture(
    dp: Res<Duckpanel>,
    mut commands: Commands,
    query: RegionQuery,
    markers: Query<(), With<DuckpanelNoCapture>>,
    shots: Query<(), With<Screenshot>>,
    mut state: ResMut<Capture>,
) {
    if !dp.screenshot_wanted() {
        return;
    }
    let Some(request) = dp.take_request() else {
        return;
    };
    let result = catch_unwind(AssertUnwindSafe(|| {
        if !markers.is_empty() {
            return Err("capture disabled");
        }
        // A despawned screenshot may never have fired its observer.
        let (window, size) = query.primary()?;
        if let Some((id, old_window)) = state.flight
            && shots.contains(id)
        {
            if old_window == window {
                return Err("capture already in progress");
            }
            commands.entity(id).try_despawn();
        }
        if request.mask() {
            let (rects, size) = query.gather()?;
            let regions = if rects.is_empty() {
                Regions::none_needed()
            } else {
                Regions::mask(rects, size)
            };
            Ok((regions, size, window))
        } else {
            Ok((Regions::none_needed(), size, window))
        }
    }))
    .unwrap_or(Err("capture failed"));
    let (regions, size, window) = match result {
        Ok(pair) => pair,
        Err(reason) => {
            request.complete(None);
            state.warn(reason);
            return;
        }
    };
    let mut pending = Some((request, regions));
    let mut entity = commands.spawn(Screenshot::primary_window());
    state.flight = Some((entity.id(), window));
    entity.observe(
        move |mut shot: On<ScreenshotCaptured>, mut state: ResMut<Capture>| {
            let Some((request, regions)) = pending.take() else {
                return;
            };
            state.flight = None;
            match catch_unwind(AssertUnwindSafe(|| {
                frame(&mut shot.event_mut().image, size)
            }))
            .unwrap_or(Err("capture failed"))
            {
                Ok((data, bgra)) => {
                    let warned = state.undrawn_warned.clone();
                    let logger = state.logger.clone();
                    Duckpanel::encode(request, data, size.0, size.1, regions, move |rgba| {
                        let pixels = rgba.as_chunks_mut::<4>().0;
                        if pixels.iter().all(|pixel| pixel[3] == 0) {
                            if !warned.swap(true, Relaxed) {
                                logger("duckpanel: screenshot skipped: window was not drawn");
                            }
                            return false;
                        }
                        if bgra {
                            for pixel in pixels {
                                pixel.swap(0, 2);
                            }
                        }
                        true
                    });
                }
                Err(reason) => {
                    request.complete(None);
                    state.warn(reason);
                }
            }
        },
    );
}

fn frame(image: &mut bevy_image::Image, size: (u32, u32)) -> Result<(Vec<u8>, bool), &'static str> {
    if (image.width(), image.height()) != size {
        return Err("frame size changed");
    }
    let bgra = match image.texture_descriptor.format {
        TextureFormat::Rgba8Unorm | TextureFormat::Rgba8UnormSrgb => false,
        TextureFormat::Bgra8Unorm | TextureFormat::Bgra8UnormSrgb => true,
        _ => return Err("unsupported frame format"),
    };
    let data = std::mem::take(&mut image.data).ok_or("unexpected frame length")?;
    if size
        .0
        .checked_mul(size.1)
        .and_then(|n| n.checked_mul(4))
        .map(|n| n as usize)
        != Some(data.len())
    {
        return Err("unexpected frame length");
    }
    Ok((data, bgra))
}
